//! What a key does in the document area.
use crate::editor::{Command, Go};
use slint::platform::Key;

#[derive(Clone, Copy, Default)]
pub struct Held {
    /// The shortcut key: Command on a Mac, Control elsewhere.
    pub control: bool,
    pub shift: bool,
    pub alt: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Press {
    Run(Command),
    /// Move the page by whole pages along with the caret.
    Page(i32, bool),
    Scroll(i32),
    Pan(i32),
    Seek(f32),
    Across(f32),
    Copy,
    Cut,
    Paste,
    /// Take the key and do nothing.
    Swallow,
    /// Leave the key to the focused element.
    Pass,
}

pub fn press(text: &str, held: Held, mac: bool, editable: bool, rows: i32) -> Press {
    let mut chars = text.chars();
    let (Some(key), None) = (chars.next(), chars.next()) else {
        return Press::Pass;
    };
    let is = |k: Key| key == char::from(k);
    let Held {
        control,
        shift,
        alt,
    } = held;
    let page = (rows - 1).max(1);
    let down = is(Key::DownArrow) || is(Key::PageDown);
    let sign = if down { 1 } else { -1 };
    // Without a caret the same keys move the page.
    if !editable && !shift {
        return match key {
            _ if is(Key::PageDown) || is(Key::PageUp) => Press::Scroll(sign * page),
            _ if is(Key::DownArrow) || is(Key::UpArrow) => {
                if mac && control {
                    Press::Seek(if down { 1. } else { 0. })
                } else {
                    Press::Scroll(sign)
                }
            }
            _ if is(Key::Home) || is(Key::End) => {
                let to = if is(Key::End) { 1. } else { 0. };
                if control {
                    Press::Seek(to)
                } else {
                    Press::Across(to)
                }
            }
            _ if is(Key::RightArrow) || is(Key::LeftArrow) => {
                let right = is(Key::RightArrow);
                if mac && control {
                    Press::Across(if right { 1. } else { 0. })
                } else {
                    Press::Pan(if right { 4 } else { -4 })
                }
            }
            _ => plain(key, held),
        };
    }
    let word = if mac { alt } else { control };
    let edge = mac && control;
    let to = match key {
        _ if is(Key::LeftArrow) && edge => Go::Home,
        _ if is(Key::RightArrow) && edge => Go::End,
        _ if is(Key::UpArrow) && edge => Go::Top,
        _ if is(Key::DownArrow) && edge => Go::Bottom,
        _ if is(Key::LeftArrow) && word => Go::WordLeft,
        _ if is(Key::RightArrow) && word => Go::WordRight,
        _ if is(Key::LeftArrow) => Go::Left,
        _ if is(Key::RightArrow) => Go::Right,
        _ if (is(Key::UpArrow) || is(Key::DownArrow)) && control => return Press::Scroll(sign),
        _ if is(Key::UpArrow) || is(Key::DownArrow) => Go::Rows(sign.into()),
        _ if is(Key::PageUp) || is(Key::PageDown) => return Press::Page(sign * page, shift),
        _ if is(Key::Home) && control => Go::Top,
        _ if is(Key::End) && control => Go::Bottom,
        _ if is(Key::Home) => Go::Home,
        _ if is(Key::End) => Go::End,
        _ if !editable => return plain(key, held),
        _ if is(Key::Delete) && shift => return Press::Cut,
        _ if is(Key::Insert) && shift => return Press::Paste,
        _ if is(Key::Insert) && control => return Press::Copy,
        _ if is(Key::Backspace) || is(Key::Delete) => {
            let forward = is(Key::Delete);
            return Press::Run(Command::Erase { forward, word });
        }
        _ if is(Key::Return) && !alt => return Press::Run(Command::Insert("\n".into())),
        _ if is(Key::Tab) && !control && !alt => {
            return Press::Run(Command::Insert("\t".into()));
        }
        // The hidden input field must not run shortcuts of its own.
        _ if is(Key::Backtab) || control && !alt => return Press::Swallow,
        _ => return Press::Pass,
    };
    Press::Run(Command::Go { to, select: shift })
}

/// A character typed into a document that is read-only for now. The document
/// answers why it does not take it.
fn plain(key: char, held: Held) -> Press {
    let special = key.is_control() || ('\u{f700}'..='\u{f7ff}').contains(&key);
    if special || held.control || held.alt {
        Press::Pass
    } else {
        Press::Run(Command::Insert(key.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_move_the_caret_when_editing_and_the_page_when_reading() {
        let key = |key: Key, control, shift, editable| {
            let held = Held {
                control,
                shift,
                alt: false,
            };
            let text = String::from(char::from(key));
            press(&text, held, false, editable, 20)
        };
        let go = |to, select| Press::Run(Command::Go { to, select });
        assert_eq!(key(Key::DownArrow, false, false, false), Press::Scroll(1));
        assert_eq!(
            key(Key::DownArrow, false, true, false),
            go(Go::Rows(1), true)
        );
        assert_eq!(
            key(Key::DownArrow, false, false, true),
            go(Go::Rows(1), false)
        );
        assert_eq!(key(Key::UpArrow, true, false, true), Press::Scroll(-1));
        assert_eq!(key(Key::PageUp, false, false, false), Press::Scroll(-19));
        assert_eq!(
            key(Key::PageUp, false, false, true),
            Press::Page(-19, false)
        );
        assert_eq!(
            key(Key::LeftArrow, true, true, true),
            go(Go::WordLeft, true)
        );
        assert_eq!(key(Key::End, true, false, true), go(Go::Bottom, false));
        assert_eq!(key(Key::Delete, false, true, true), Press::Cut);
        // Keys that change text do nothing while reading.
        assert_eq!(key(Key::Delete, false, false, false), Press::Pass);
        assert_eq!(key(Key::Delete, false, true, false), Press::Pass);
    }

    #[test]
    fn typed_characters_reach_the_input_field_or_are_refused() {
        let none = Held::default();
        let control = Held {
            control: true,
            ..none
        };
        assert_eq!(press("a", none, false, true, 20), Press::Pass);
        let refused = Press::Run(Command::Insert("a".into()));
        assert_eq!(press("a", none, false, false, 20), refused);
        assert_eq!(press("z", control, false, true, 20), Press::Swallow);
        assert_eq!(press("z", control, false, false, 20), Press::Pass);
        // AltGr types a character with both keys held.
        let alt = Held {
            alt: true,
            ..control
        };
        assert_eq!(press("@", alt, false, true, 20), Press::Pass);
    }
}
