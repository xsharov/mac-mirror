use input_event::{Event, KeyboardEvent, scancode::Linux};

use super::protocol::PlaybackKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    CopyRegion,
    CommandBackspace,
    Playback(PlaybackKey),
}

impl Action {
    pub(super) fn from_key(key: u32) -> Option<Self> {
        match Linux::try_from(key).ok()? {
            Linux::KeySysrq => Some(Self::CopyRegion),
            Linux::KeyDelete => Some(Self::CommandBackspace),
            Linux::KeyPrevioussong => Some(Self::Playback(PlaybackKey::Previous)),
            Linux::KeyPlaypause => Some(Self::Playback(PlaybackKey::PlayPause)),
            Linux::KeyNextsong => Some(Self::Playback(PlaybackKey::Next)),
            Linux::KeyStopcd => Some(Self::Playback(PlaybackKey::Stop)),
            _ => None,
        }
    }

    fn bit(self) -> u8 {
        match self {
            Self::CopyRegion => 1 << 4,
            Self::CommandBackspace => 1 << 5,
            Self::Playback(key) => 1 << (key as u8),
        }
    }
}

#[derive(Default)]
pub(super) struct SpecialKeys {
    pressed: u8,
}

impl SpecialKeys {
    pub(super) fn consume(
        &mut self,
        event: Event,
        perform: impl FnOnce(Action) -> Result<(), String>,
    ) -> Result<bool, String> {
        let Event::Keyboard(KeyboardEvent::Key { key, state, .. }) = event else {
            return Ok(false);
        };
        let Some(action) = Action::from_key(key) else {
            return Ok(false);
        };
        let bit = action.bit();
        if state == 0 {
            self.pressed &= !bit;
        } else if state == 1 && self.pressed & bit == 0 {
            self.pressed |= bit;
            perform(action)?;
        }
        Ok(true)
    }
}

#[cfg(target_os = "macos")]
pub(super) fn perform(action: Action) -> Result<(), String> {
    match action {
        Action::Playback(command) => crate::audio::execute_playback(command),
        Action::CopyRegion | Action::CommandBackspace => {
            for event in shortcut(action)? {
                event.post(core_graphics::event::CGEventTapLocation::HID);
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
fn shortcut(action: Action) -> Result<[core_graphics::event::CGEvent; 2], String> {
    use core_graphics::{
        event::{CGEvent, CGEventFlags},
        event_source::{CGEventSource, CGEventSourceStateID},
    };
    const ANSI_4: u16 = 0x15;
    const BACKSPACE: u16 = 0x33;
    let (key, flags) = match action {
        Action::CopyRegion => (
            ANSI_4,
            CGEventFlags::CGEventFlagCommand
                | CGEventFlags::CGEventFlagControl
                | CGEventFlags::CGEventFlagShift,
        ),
        Action::CommandBackspace => (BACKSPACE, CGEventFlags::CGEventFlagCommand),
        Action::Playback(_) => return Err("unsupported keyboard shortcut".into()),
    };
    let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
        .map_err(|_| "could not create shortcut event source")?;
    let make = |down| {
        let event = CGEvent::new_keyboard_event(source.clone(), key, down)
            .map_err(|_| "could not create shortcut key event".to_owned())?;
        event.set_flags(flags);
        Ok::<_, String>(event)
    };
    Ok([make(true)?, make(false)?])
}

#[cfg(test)]
mod tests {
    use super::*;
    use input_event::scancode::Windows;

    fn key(scan: u32, state: u8) -> Event {
        let linux = Linux::try_from(Windows::try_from(scan).unwrap()).unwrap();
        Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key: linux as u32,
            state,
        })
    }

    #[test]
    fn extended_windows_keys_fire_only_on_a_fresh_press() {
        let mut keys = SpecialKeys::default();
        for (code, expected) in [
            (0xe037, Action::CopyRegion),
            (0xe053, Action::CommandBackspace),
            (0xe010, Action::Playback(PlaybackKey::Previous)),
            (0xe019, Action::Playback(PlaybackKey::Next)),
            (0xe022, Action::Playback(PlaybackKey::PlayPause)),
            (0xe024, Action::Playback(PlaybackKey::Stop)),
        ] {
            let mut fired = Vec::new();
            for state in [0, 1, 1, 2, 0, 0, 1, 0] {
                assert!(
                    keys.consume(key(code, state), |action| {
                        fired.push(action);
                        Ok(())
                    })
                    .unwrap()
                );
            }
            assert_eq!(fired, [expected, expected]);
        }
        for scan in [0x0e, 0x53, 0x37, 0x1e, 0xe020, 0xe02e, 0xe030] {
            assert!(
                !keys
                    .consume(key(scan, 1), |_| panic!("normal key intercepted"))
                    .unwrap()
            );
        }
    }

    #[test]
    fn errors_do_not_turn_holding_a_key_into_repeated_actions() {
        let mut keys = SpecialKeys::default();
        assert!(
            keys.consume(key(0xe037, 1), |_| Err("failed".into()))
                .is_err()
        );
        assert!(keys.consume(key(0xe037, 1), |_| panic!()).unwrap());
        assert!(keys.consume(key(0xe037, 0), |_| panic!()).unwrap());
        assert!(keys.consume(key(0xe037, 1), |_| Ok(())).unwrap());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn region_selection_posts_only_digit_four_with_clipboard_modifiers() {
        use core_graphics::event::{CGEventFlags, CGEventType, EventField};
        let [down, up] = shortcut(Action::CopyRegion).unwrap();
        assert!(matches!(down.get_type(), CGEventType::KeyDown));
        assert!(matches!(up.get_type(), CGEventType::KeyUp));
        for event in [down, up] {
            assert_eq!(
                event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE),
                21
            );
            assert_eq!(
                event.get_flags(),
                CGEventFlags::CGEventFlagCommand
                    | CGEventFlags::CGEventFlagControl
                    | CGEventFlags::CGEventFlagShift
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn delete_is_one_backspace_chord_without_other_modifiers() {
        use core_graphics::event::{CGEventFlags, CGEventType, EventField};
        let [down, up] = shortcut(Action::CommandBackspace).unwrap();
        assert!(matches!(down.get_type(), CGEventType::KeyDown));
        assert!(matches!(up.get_type(), CGEventType::KeyUp));
        for event in [down, up] {
            assert_eq!(
                event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE),
                0x33
            );
            assert_eq!(event.get_flags(), CGEventFlags::CGEventFlagCommand);
        }
    }
}
