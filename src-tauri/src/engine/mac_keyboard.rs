use input_event::{KeyboardEvent, scancode::Linux};

const SHIFT: u32 = 1;
const CAPS: u32 = 1 << 1;
const CONTROL: u32 = 1 << 2;
const OPTION: u32 = 1 << 3;
const COMMAND: u32 = 1 << 6;
const MODIFIERS: u32 = SHIFT | CAPS | CONTROL | OPTION | COMMAND;

fn modifier(key: Linux) -> u32 {
    match key {
        Linux::KeyLeftShift | Linux::KeyRightShift => SHIFT,
        Linux::KeyLeftCtrl | Linux::KeyRightCtrl => CONTROL,
        Linux::KeyLeftAlt | Linux::KeyRightalt => OPTION,
        Linux::KeyLeftMeta | Linux::KeyRightmeta => COMMAND,
        Linux::KeyCapsLock => CAPS,
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Transition {
    Down,
    Repeat,
    Up,
    Flags,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Stroke {
    key: Option<Linux>,
    transition: Transition,
    modifiers: u32,
}

#[derive(Default)]
pub(super) struct MacKeyboard {
    held: Vec<Linux>,
    modifiers: u32,
}

impl MacKeyboard {
    fn update(&mut self, event: KeyboardEvent) -> Option<Stroke> {
        match event {
            KeyboardEvent::Key { key, state, .. } => self.key(Linux::try_from(key).ok()?, state),
            KeyboardEvent::Modifiers {
                depressed,
                latched,
                locked,
                ..
            } => {
                self.modifiers = (depressed | latched | locked) & MODIFIERS;
                self.held.retain(|&key| {
                    let mask = modifier(key);
                    mask == 0 || (depressed & mask) != 0
                });
                Some(Stroke {
                    key: None,
                    transition: Transition::Flags,
                    modifiers: self.modifiers,
                })
            }
        }
    }

    fn key(&mut self, key: Linux, state: u8) -> Option<Stroke> {
        let mask = modifier(key);
        let held = self.held.iter().position(|&k| k == key);
        let transition = match (state, held) {
            (0, Some(index)) => {
                self.held.remove(index);
                Transition::Up
            }
            (0, None) if mask != 0 && mask != CAPS && self.modifiers & mask != 0 => Transition::Up,
            (1, None) => {
                self.held.push(key);
                Transition::Down
            }
            (1 | 2, Some(_)) if mask == 0 => Transition::Repeat,
            _ => return None,
        };
        if mask == CAPS {
            if transition == Transition::Down {
                self.modifiers ^= CAPS;
            }
        } else if mask != 0 {
            if self.held.iter().any(|&active| modifier(active) == mask) {
                self.modifiers |= mask;
            } else {
                self.modifiers &= !mask;
            }
        }
        Some(Stroke {
            key: Some(key),
            transition: if mask == 0 {
                transition
            } else {
                Transition::Flags
            },
            modifiers: self.modifiers,
        })
    }

    fn releases(&mut self) -> Vec<Stroke> {
        let mut keys = self.held.clone();
        keys.sort_by_key(|&key| modifier(key) != 0);
        let mut releases: Vec<_> = keys
            .into_iter()
            .filter_map(|key| self.key(key, 0))
            .collect();
        if self.modifiers != 0 {
            self.modifiers = 0;
            releases.push(Stroke {
                key: None,
                transition: Transition::Flags,
                modifiers: 0,
            });
        }
        releases
    }

    #[cfg(target_os = "macos")]
    pub(super) fn consume(&mut self, event: KeyboardEvent) -> Result<(), String> {
        if let Some(stroke) = self.update(event) {
            stroke.post()?;
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub(super) fn release_all(&mut self) {
        for stroke in self.releases() {
            if let Err(error) = stroke.post() {
                log::warn!("could not release remote input: {error}");
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl Stroke {
    fn native_event(self) -> Result<Option<core_graphics::event::CGEvent>, String> {
        use core_graphics::{
            event::{CGEvent, CGEventFlags, CGEventType, EventField},
            event_source::{CGEventSource, CGEventSourceStateID},
        };
        use keycode::{KeyMap, KeyMapping};

        let mut flags = CGEventFlags::empty();
        for (mask, flag) in [
            (SHIFT, CGEventFlags::CGEventFlagShift),
            (CAPS, CGEventFlags::CGEventFlagAlphaShift),
            (CONTROL, CGEventFlags::CGEventFlagControl),
            (OPTION, CGEventFlags::CGEventFlagAlternate),
            (COMMAND, CGEventFlags::CGEventFlagCommand),
        ] {
            if self.modifiers & mask != 0 {
                flags |= flag;
            }
        }
        let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
            .map_err(|_| "could not create keyboard event source")?;
        let event = if let Some(key) = self.key {
            let Ok(mapping) = KeyMap::from_key_mapping(KeyMapping::Evdev(key as u16)) else {
                return Ok(None);
            };
            if mapping.mac == u16::MAX {
                return Ok(None);
            }
            if matches!(mapping.mac, 0x7b..=0x7e) {
                flags |= CGEventFlags::CGEventFlagNumericPad | CGEventFlags::CGEventFlagSecondaryFn;
            }
            CGEvent::new_keyboard_event(source, mapping.mac, self.transition != Transition::Up)
        } else {
            CGEvent::new(source)
        }
        .map_err(|_| "could not create keyboard event")?;
        if self.transition == Transition::Flags {
            event.set_type(CGEventType::FlagsChanged);
        } else {
            event.set_integer_value_field(
                EventField::KEYBOARD_EVENT_AUTOREPEAT,
                i64::from(self.transition == Transition::Repeat),
            );
        }
        event.set_flags(flags);
        Ok(Some(event))
    }

    fn post(self) -> Result<(), String> {
        if let Some(event) = self.native_event()? {
            event.post(core_graphics::event::CGEventTapLocation::HID);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Linux::*;

    fn key(key: Linux, state: u8, time: u32) -> KeyboardEvent {
        KeyboardEvent::Key {
            key: key as u32,
            state,
            time,
        }
    }

    fn modifiers(depressed: u32, latched: u32, locked: u32) -> KeyboardEvent {
        KeyboardEvent::Modifiers {
            depressed,
            latched,
            locked,
            group: 0,
        }
    }

    #[test]
    fn delayed_release_does_not_invent_repeats_or_release_an_overlapping_letter() {
        let mut keyboard = MacKeyboard::default();
        let events = [
            key(KeySpace, 1, 0),
            key(KeyA, 1, 950),
            key(KeySpace, 0, 980),
            key(KeySpace, 0, 981),
            key(KeyA, 0, 2_500),
        ];
        let actual: Vec<_> = events
            .into_iter()
            .filter_map(|event| keyboard.update(event))
            .map(|stroke| (stroke.key.unwrap(), stroke.transition))
            .collect();
        assert_eq!(
            actual,
            [
                (KeySpace, Transition::Down),
                (KeyA, Transition::Down),
                (KeySpace, Transition::Up),
                (KeyA, Transition::Up),
            ]
        );
        assert!(keyboard.releases().is_empty());
    }

    #[test]
    fn only_repeats_from_the_sender_reach_a_held_key() {
        let mut keyboard = MacKeyboard::default();
        for code in [KeySpace, KeyA, KeyLeft] {
            let actual: Vec<_> = [2, 1, 1, 2, 0, 2, 0]
                .into_iter()
                .filter_map(|state| keyboard.update(key(code, state, 0)))
                .map(|stroke| stroke.transition)
                .collect();
            assert_eq!(
                actual,
                [
                    Transition::Down,
                    Transition::Repeat,
                    Transition::Repeat,
                    Transition::Up
                ]
            );
        }
    }

    #[test]
    fn releasing_one_side_preserves_the_other_and_modifier_repeats_are_ignored() {
        for (left, right, mask) in [
            (KeyLeftShift, KeyRightShift, SHIFT),
            (KeyLeftCtrl, KeyRightCtrl, CONTROL),
            (KeyLeftMeta, KeyRightmeta, COMMAND),
            (KeyLeftAlt, KeyRightalt, OPTION),
        ] {
            let mut keyboard = MacKeyboard::default();
            keyboard.key(left, 1);
            assert!(keyboard.key(left, 1).is_none());
            keyboard.key(right, 1);
            assert_eq!(keyboard.key(left, 0).unwrap().modifiers, mask);
            assert_eq!(keyboard.key(KeyA, 1).unwrap().modifiers, mask);
            assert_eq!(keyboard.key(right, 0).unwrap().modifiers, 0);
        }
    }

    #[test]
    fn caps_lock_toggles_once_and_snapshots_reconcile_with_key_events() {
        let mut keyboard = MacKeyboard::default();
        keyboard.key(KeyCapsLock, 1);
        keyboard.key(KeyCapsLock, 1);
        assert_eq!(keyboard.key(KeyCapsLock, 0).unwrap().modifiers, CAPS);
        assert_eq!(keyboard.key(KeyCapsLock, 1).unwrap().modifiers, 0);
        keyboard.key(KeyCapsLock, 0);
        keyboard.key(KeyLeftCtrl, 1);
        keyboard.update(modifiers(COMMAND, SHIFT, CAPS));
        assert_eq!(
            keyboard.key(KeyA, 1).unwrap().modifiers,
            COMMAND | SHIFT | CAPS
        );
        assert_eq!(
            keyboard.key(KeyRightmeta, 0).unwrap().modifiers,
            SHIFT | CAPS
        );
        keyboard.update(modifiers(0, 0, 0));
        assert_eq!(keyboard.key(KeyA, 0).unwrap().modifiers, 0);
        assert!(keyboard.releases().is_empty());
    }

    #[test]
    fn reset_releases_ordinary_keys_before_modifiers_and_clears_snapshots() {
        let mut keyboard = MacKeyboard::default();
        keyboard.update(modifiers(0, 0, CAPS));
        keyboard.key(KeyLeftCtrl, 1);
        keyboard.key(KeySpace, 1);
        keyboard.key(KeyA, 1);
        let released = keyboard.releases();
        assert_eq!(released.len(), 4);
        assert_eq!(released[0].key, Some(KeySpace));
        assert_eq!(released[1].key, Some(KeyA));
        assert_eq!(released[1].modifiers, CONTROL | CAPS);
        assert_eq!(released[2].key, Some(KeyLeftCtrl));
        assert_eq!(released[3].modifiers, 0);
        assert!(keyboard.releases().is_empty());
        assert_eq!(keyboard.key(KeyA, 1).unwrap().modifiers, 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_event_fields_distinguish_zero_keycode_repeats_and_navigation_flags() {
        use core_graphics::event::{CGEventFlags, CGEventType, EventField};
        let mut keyboard = MacKeyboard::default();
        let mut event = |code, state| {
            keyboard
                .key(code, state)
                .unwrap()
                .native_event()
                .unwrap()
                .unwrap()
        };
        let a = event(KeyA, 1);
        assert_eq!(
            a.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE),
            0
        );
        assert_eq!(
            a.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT),
            0
        );
        let repeat = event(KeyA, 1);
        assert_eq!(
            repeat.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT),
            1
        );
        assert!(matches!(event(KeyA, 0).get_type(), CGEventType::KeyUp));
        assert!(matches!(
            event(KeyLeftCtrl, 1).get_type(),
            CGEventType::FlagsChanged
        ));
        let space = event(KeySpace, 1);
        assert_eq!(
            space.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE),
            0x31
        );
        assert_eq!(space.get_flags(), CGEventFlags::CGEventFlagControl);
        let arrow = event(KeyLeft, 1);
        assert_eq!(
            arrow.get_flags(),
            CGEventFlags::CGEventFlagControl
                | CGEventFlags::CGEventFlagNumericPad
                | CGEventFlags::CGEventFlagSecondaryFn
        );
        assert!(
            keyboard
                .key(KeySysrq, 1)
                .unwrap()
                .native_event()
                .unwrap()
                .is_none()
        );
    }
}
