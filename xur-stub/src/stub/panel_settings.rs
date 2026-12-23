//! What a script gives either overlay in the same words: the name of a key,
//! and a scale for the panel.

/// The short name of a key, and the name Unity's `KeyCode` gives it.
const SHORT_NAMES: &[(&str, &str)] = &[
    ("esc", "Escape"),
    ("enter", "Return"),
    ("ins", "Insert"),
    ("del", "Delete"),
    ("up", "UpArrow"),
    ("down", "DownArrow"),
    ("left", "LeftArrow"),
    ("right", "RightArrow"),
    ("lshift", "LeftShift"),
    ("rshift", "RightShift"),
    ("lctrl", "LeftControl"),
    ("rctrl", "RightControl"),
    ("lalt", "LeftAlt"),
    ("ralt", "RightAlt"),
];

/// The name Unity gives the key a script calls `name`: `name` itself, unless
/// it is one of the short names, in any letter case.
pub(crate) fn full_key_name(name: &str) -> &str {
    SHORT_NAMES
        .iter()
        .find(|(short, _)| short.eq_ignore_ascii_case(name))
        .map_or(name, |&(_, full)| full)
}

/// `factor` as a panel's scale: `None` unless it is a positive number that an
/// `f32` holds.
pub(crate) fn scale(factor: f64) -> Option<f32> {
    let scale = factor as f32;
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_name_stands_for_the_full_one() {
        assert_eq!(full_key_name("esc"), "Escape");
        assert_eq!(full_key_name("LShift"), "LeftShift");
        assert_eq!(full_key_name("PageUp"), "PageUp");
        assert_eq!(full_key_name("no such key"), "no such key");
    }

    #[test]
    fn a_scale_is_finite_and_positive() {
        assert_eq!(scale(0.75), Some(0.75));
        for refused in [
            0.0,
            -1.0,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            // Out of an `f32`'s range either way.
            1e300,
            1e-300,
        ] {
            assert_eq!(scale(refused), None, "{refused}");
        }
    }
}
