#[cfg(target_os = "macos")]
use input_event::Event;
use input_event::{KeyboardEvent, scancode::Linux};

use super::{
    SHORTCUT_ALT_MASK, SHORTCUT_CONTROL_MASK, SHORTCUT_META_MASK, SHORTCUT_SHIFT_MASK,
    shortcut_modifier_key,
};

const XKB_GROUPS: [(u32, u16); 4] = [
    (1, SHORTCUT_SHIFT_MASK),
    (1 << 2, SHORTCUT_CONTROL_MASK),
    (1 << 3, SHORTCUT_ALT_MASK),
    (1 << 6, SHORTCUT_META_MASK),
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Stroke {
    Key(u16, bool),
    Unicode(&'static str),
}

fn mapping(key: Linux, shift: bool) -> Option<Stroke> {
    use Linux::*;
    use Stroke::*;
    match (key, shift) {
        (KeySlash, false) => Some(Key(0x1a, true)),
        (KeySlash, true) => Some(Key(0x16, true)),
        (KeyBackslash, false) => Some(Unicode("\\")),
        (KeyBackslash, true) => Some(Key(0x2c, false)),
        (KeyGrave, _) => Some(Key(0x2a, shift)),
        (Key4, true) => Some(Key(0x1c, true)),
        (Key5, true) => Some(Key(0x15, true)),
        (Key6, true) => Some(Key(0x17, true)),
        (Key7, true) => Some(Key(0x2c, true)),
        (Key8, true) => Some(Unicode("*")),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct RussianKeys {
    held: u16,
    snapshot: u16,
    caps: bool,
    pressed: u64,
    remapped: u64,
}

#[derive(PartialEq, Debug)]
enum Route {
    Native,
    Suppress,
    Type(Stroke),
}

impl RussianKeys {
    fn route(&mut self, event: KeyboardEvent, russian: bool) -> Route {
        let (key, state) = match event {
            KeyboardEvent::Modifiers {
                depressed,
                latched,
                locked,
                ..
            } => {
                self.caps = locked & 2 != 0;
                let active = depressed | latched | locked;
                self.snapshot = 0;
                for (xkb, group) in XKB_GROUPS {
                    if active & xkb != 0 {
                        self.snapshot |= group;
                    } else {
                        self.held &= !group;
                    }
                }
                return Route::Native;
            }
            KeyboardEvent::Key { key, state, .. } => (key, state),
        };
        if let Some((bit, _)) = shortcut_modifier_key(key) {
            for (_, group) in XKB_GROUPS {
                if bit & group != 0 {
                    self.snapshot &= !group;
                }
            }
            if state == 0 {
                self.held &= !bit;
            } else {
                self.held |= bit;
            }
            return Route::Native;
        }
        let Ok(code) = Linux::try_from(key) else {
            return Route::Native;
        };
        if mapping(code, true).is_none() {
            return Route::Native;
        }
        let bit = 1u64 << key;
        let captured = self.remapped & bit != 0;
        if state == 0 {
            self.pressed &= !bit;
            self.remapped &= !bit;
            return if captured {
                Route::Suppress
            } else {
                Route::Native
            };
        }
        let modifiers = self.held | self.snapshot;
        let stroke = if russian && modifiers & !SHORTCUT_SHIFT_MASK == 0 {
            mapping(code, modifiers & SHORTCUT_SHIFT_MASK != 0)
        } else {
            None
        };
        if self.pressed & bit == 0 && state == 1 {
            self.pressed |= bit;
            if stroke.is_some() {
                self.remapped |= bit;
            }
        }
        if self.remapped & bit == 0 {
            Route::Native
        } else {
            stroke.map_or(Route::Suppress, Route::Type)
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn consume(&mut self, event: Event) -> Result<bool, String> {
        let Event::Keyboard(keyboard) = event else {
            return Ok(false);
        };
        match self.route(keyboard, crate::input_source::is_russian()) {
            Route::Native => Ok(false),
            Route::Suppress => Ok(true),
            Route::Type(stroke) => {
                for event in stroke.events(self.caps)? {
                    event.post(core_graphics::event::CGEventTapLocation::HID);
                }
                Ok(true)
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl Stroke {
    fn events(self, caps: bool) -> Result<[core_graphics::event::CGEvent; 2], String> {
        use core_graphics::{
            event::{CGEvent, CGEventFlags},
            event_source::{CGEventSource, CGEventSourceStateID},
        };
        let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
            .map_err(|_| "could not create keyboard event source")?;
        let (key, shift) = match self {
            Stroke::Key(key, shift) => (key, shift),
            Stroke::Unicode(_) => (0, false),
        };
        let make = |down| {
            let event = CGEvent::new_keyboard_event(source.clone(), key, down)
                .map_err(|_| "could not create keyboard event")?;
            let mut flags = CGEventFlags::empty();
            if shift {
                flags |= CGEventFlags::CGEventFlagShift;
            }
            if key == 0x2a
                && (caps
                    || event
                        .get_flags()
                        .contains(CGEventFlags::CGEventFlagAlphaShift))
            {
                flags |= CGEventFlags::CGEventFlagAlphaShift;
            }
            event.set_flags(flags);
            if let Stroke::Unicode(text) = self {
                event.set_string(text);
            }
            Ok::<_, String>(event)
        };
        Ok([make(true)?, make(false)?])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Linux::*;
    use Route::*;
    use Stroke::*;

    fn key(code: Linux, state: u8) -> KeyboardEvent {
        KeyboardEvent::Key {
            time: 0,
            key: code as u32,
            state,
        }
    }

    #[test]
    fn windows_russian_punctuation_uses_native_russian_keys_and_unicode_fallbacks() {
        for (code, plain, shifted) in [
            (KeySlash, Some(Key(0x1a, true)), Key(0x16, true)),
            (KeyBackslash, Some(Unicode("\\")), Key(0x2c, false)),
            (KeyGrave, Some(Key(0x2a, false)), Key(0x2a, true)),
            (Key4, None, Key(0x1c, true)),
            (Key5, None, Key(0x15, true)),
            (Key6, None, Key(0x17, true)),
            (Key7, None, Key(0x2c, true)),
            (Key8, None, Unicode("*")),
        ] {
            assert_eq!(mapping(code, false), plain);
            assert_eq!(mapping(code, true), Some(shifted));
        }
        for code in [KeyDot, KeyComma, KeyKpDot, KeyA, Key3, Key9] {
            assert_eq!(mapping(code, false), None);
            assert_eq!(mapping(code, true), None);
        }
    }

    #[test]
    fn layout_and_modifier_changes_do_not_leak_releases() {
        let mut keys = RussianKeys::default();
        assert_eq!(keys.route(key(KeySlash, 1), false), Native);
        assert_eq!(keys.route(key(KeySlash, 1), true), Native);
        assert_eq!(keys.route(key(KeySlash, 0), true), Native);
        for state in [1, 1, 2] {
            assert_eq!(
                keys.route(key(KeySlash, state), true),
                Type(Key(0x1a, true))
            );
        }
        assert_eq!(keys.route(key(KeySlash, 1), false), Suppress);
        assert_eq!(keys.route(key(KeySlash, 0), false), Suppress);
        assert_eq!(keys.route(key(KeyRightShift, 1), true), Native);
        assert_eq!(keys.route(key(KeyLeftShift, 1), true), Native);
        assert_eq!(keys.route(key(KeyRightShift, 0), true), Native);
        assert_eq!(keys.route(key(Key8, 1), true), Type(Unicode("*")));
        assert_eq!(keys.route(key(KeyLeftShift, 0), true), Native);
        assert_eq!(keys.route(key(Key8, 0), true), Suppress);
        assert_eq!(keys.route(key(Key8, 1), true), Native);
    }

    #[test]
    fn shortcuts_bypass_translation_with_both_sides_and_snapshots() {
        let mut keys = RussianKeys::default();
        for modifier in [
            KeyLeftCtrl,
            KeyRightCtrl,
            KeyLeftAlt,
            KeyRightalt,
            KeyLeftMeta,
            KeyRightmeta,
        ] {
            assert_eq!(keys.route(key(modifier, 1), true), Native);
            assert_eq!(keys.route(key(KeySlash, 1), true), Native);
            assert_eq!(keys.route(key(KeySlash, 0), true), Native);
            assert_eq!(keys.route(key(modifier, 0), true), Native);
        }
        for depressed in [4, 8, 64, 1] {
            let snapshot = KeyboardEvent::Modifiers {
                depressed,
                latched: 0,
                locked: 2,
                group: 0,
            };
            assert_eq!(keys.route(snapshot, true), Native);
            assert!(keys.caps);
            let shifted = depressed == 1;
            assert_eq!(
                keys.route(key(KeyGrave, 1), true),
                if shifted {
                    Type(Key(0x2a, true))
                } else {
                    Native
                }
            );
            assert_eq!(
                keys.route(key(KeyGrave, 0), true),
                if shifted { Suppress } else { Native }
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn synthetic_pairs_keep_only_the_needed_flags() {
        use core_graphics::event::{CGEventFlags, CGEventType, EventField};
        for (stroke, key, flags) in [
            (Key(0x2a, false), 0x2a, CGEventFlags::CGEventFlagAlphaShift),
            (Key(0x16, true), 0x16, CGEventFlags::CGEventFlagShift),
            (Unicode("*"), 0, CGEventFlags::empty()),
        ] {
            let [down, up] = stroke.events(true).unwrap();
            assert!(matches!(down.get_type(), CGEventType::KeyDown));
            assert!(matches!(up.get_type(), CGEventType::KeyUp));
            for event in [down, up] {
                assert_eq!(
                    event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE),
                    key
                );
                assert_eq!(event.get_flags(), flags);
            }
        }
    }
}
