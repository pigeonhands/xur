//! The keys a script can ask the overlay about, by name.

use runga::egui::Key;

use crate::stub::panel_settings::full_key_name;

/// Each key egui has that Unity has too, by the name Unity gives it. (egui
/// doesn't tell a digit of the keypad from the one above the letters.)
const KEYS: &[(&str, Key)] = &[
    ("Escape", Key::Escape),
    ("Space", Key::Space),
    ("Tab", Key::Tab),
    ("Return", Key::Enter),
    ("Backspace", Key::Backspace),
    ("Insert", Key::Insert),
    ("Delete", Key::Delete),
    ("Home", Key::Home),
    ("End", Key::End),
    ("PageUp", Key::PageUp),
    ("PageDown", Key::PageDown),
    ("UpArrow", Key::ArrowUp),
    ("DownArrow", Key::ArrowDown),
    ("LeftArrow", Key::ArrowLeft),
    ("RightArrow", Key::ArrowRight),
    ("LeftShift", Key::ShiftLeft),
    ("RightShift", Key::ShiftRight),
    ("LeftControl", Key::ControlLeft),
    ("RightControl", Key::ControlRight),
    ("LeftAlt", Key::AltLeft),
    ("RightAlt", Key::AltRight),
    ("CapsLock", Key::CapsLock),
    ("Numlock", Key::NumLock),
    ("ScrollLock", Key::ScrollLock),
    ("Print", Key::PrintScreen),
    ("Pause", Key::Pause),
    ("Menu", Key::Menu),
    ("Help", Key::Help),
    ("Clear", Key::Clear),
    ("Comma", Key::Comma),
    ("Minus", Key::Minus),
    ("Period", Key::Period),
    ("Plus", Key::Plus),
    ("Equals", Key::Equals),
    ("Colon", Key::Colon),
    ("Semicolon", Key::Semicolon),
    ("Slash", Key::Slash),
    ("Backslash", Key::Backslash),
    ("Pipe", Key::Pipe),
    ("Question", Key::Questionmark),
    ("Exclaim", Key::Exclamationmark),
    ("LeftBracket", Key::OpenBracket),
    ("RightBracket", Key::CloseBracket),
    ("LeftCurlyBracket", Key::OpenCurlyBracket),
    ("RightCurlyBracket", Key::CloseCurlyBracket),
    ("BackQuote", Key::Backtick),
    ("Quote", Key::Quote),
    ("F1", Key::F1),
    ("F2", Key::F2),
    ("F3", Key::F3),
    ("F4", Key::F4),
    ("F5", Key::F5),
    ("F6", Key::F6),
    ("F7", Key::F7),
    ("F8", Key::F8),
    ("F9", Key::F9),
    ("F10", Key::F10),
    ("F11", Key::F11),
    ("F12", Key::F12),
    ("F13", Key::F13),
    ("F14", Key::F14),
    ("F15", Key::F15),
    ("Alpha0", Key::Num0),
    ("Alpha1", Key::Num1),
    ("Alpha2", Key::Num2),
    ("Alpha3", Key::Num3),
    ("Alpha4", Key::Num4),
    ("Alpha5", Key::Num5),
    ("Alpha6", Key::Num6),
    ("Alpha7", Key::Num7),
    ("Alpha8", Key::Num8),
    ("Alpha9", Key::Num9),
    ("A", Key::A),
    ("B", Key::B),
    ("C", Key::C),
    ("D", Key::D),
    ("E", Key::E),
    ("F", Key::F),
    ("G", Key::G),
    ("H", Key::H),
    ("I", Key::I),
    ("J", Key::J),
    ("K", Key::K),
    ("L", Key::L),
    ("M", Key::M),
    ("N", Key::N),
    ("O", Key::O),
    ("P", Key::P),
    ("Q", Key::Q),
    ("R", Key::R),
    ("S", Key::S),
    ("T", Key::T),
    ("U", Key::U),
    ("V", Key::V),
    ("W", Key::W),
    ("X", Key::X),
    ("Y", Key::Y),
    ("Z", Key::Z),
];

/// The egui key `name` names, by its short name or the one Unity gives it.
/// Letter case and underscores make no difference to the latter.
pub(super) fn key_named(name: &str) -> Option<Key> {
    let name = full_key_name(name).replace('_', "");
    KEYS.iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(&name))
        .map(|&(_, key)| key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_has_its_short_name_and_the_one_unity_gives_it() {
        for (name, key) in [
            ("F1", Key::F1),
            ("f12", Key::F12),
            ("Esc", Key::Escape),
            ("escape", Key::Escape),
            ("ENTER", Key::Enter),
            ("return", Key::Enter),
            ("ins", Key::Insert),
            ("down", Key::ArrowDown),
            ("DownArrow", Key::ArrowDown),
            ("page_up", Key::PageUp),
            ("lshift", Key::ShiftLeft),
            ("a", Key::A),
            ("Alpha1", Key::Num1),
        ] {
            assert_eq!(key_named(name), Some(key), "{name}");
        }
        for unknown in ["", "_", "F99", "no such key", "Mouse0"] {
            assert_eq!(key_named(unknown), None, "{unknown}");
        }
    }

    /// A name that works on the overlay works in a Unity game's panel.
    #[cfg(feature = "egui")]
    #[test]
    fn every_key_is_one_of_unitys_by_the_same_name() {
        use hao_il2cpp_unity::KeyCode;

        for (index, (name, key)) in KEYS.iter().enumerate() {
            assert!(KeyCode::from_name(name).is_some(), "{name}");
            assert!(
                KEYS[..index].iter().all(|(_, other)| other != key),
                "{name} has the key of another name"
            );
        }
    }
}
