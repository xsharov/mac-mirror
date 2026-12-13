use super::*;
use input_event::scancode::Linux::*;

fn translate(
    state: &mut ClipboardShortcutState,
    key: input_event::scancode::Linux,
    down: u8,
) -> Vec<protocol::InputEvent> {
    state.translate(
        shortcut_key_input(1, key as u32, down),
        ClipboardShortcuts {
            copy: ShortcutModifier::Control,
            paste: ShortcutModifier::Control,
        },
        ShortcutModifier::Meta,
    )
}

fn enabled() -> ClipboardShortcutState {
    ClipboardShortcutState {
        windows_text_shortcuts: true,
        ..Default::default()
    }
}

#[test]
fn editing_and_navigation_apply_only_to_the_chosen_control_chords() {
    for (source, target, modifier) in [
        (KeyA, KeyA, KeyLeftMeta),
        (KeyF, KeyF, KeyLeftMeta),
        (KeyX, KeyX, KeyLeftMeta),
        (KeyZ, KeyZ, KeyLeftMeta),
        (KeyB, KeyB, KeyLeftMeta),
        (KeyI, KeyI, KeyLeftMeta),
        (KeyU, KeyU, KeyLeftMeta),
        (KeyK, KeyK, KeyLeftMeta),
        (KeyLeft, KeyLeft, KeyLeftAlt),
        (KeyRight, KeyRight, KeyLeftAlt),
        (KeyUp, KeyUp, KeyLeftAlt),
        (KeyDown, KeyDown, KeyLeftAlt),
        (KeyBackspace, KeyBackspace, KeyLeftAlt),
        (KeyHome, KeyUp, KeyLeftMeta),
        (KeyEnd, KeyDown, KeyLeftMeta),
    ] {
        let mut state = enabled();
        assert!(translate(&mut state, KeyRightCtrl, 1).is_empty());
        assert_eq!(
            translate(&mut state, source, 1),
            [
                shortcut_key_input(1, modifier as u32, 1),
                shortcut_key_input(1, target as u32, 1)
            ]
        );
        assert_eq!(
            translate(&mut state, source, 1),
            [shortcut_key_input(1, target as u32, 1)]
        );
        assert_eq!(
            translate(&mut state, KeyRightCtrl, 0),
            [
                shortcut_key_input(1, target as u32, 0),
                shortcut_key_input(1, modifier as u32, 0)
            ]
        );
        assert!(translate(&mut state, source, 0).is_empty());
        assert_eq!(state.pressed_modifiers, 0);
        assert!(state.take_action().is_none());
    }
}

#[test]
fn releasing_control_stops_option_backspace_before_the_next_repeat() {
    let mut state = enabled();
    translate(&mut state, KeyLeftCtrl, 1);
    translate(&mut state, KeyBackspace, 1);
    translate(&mut state, KeyRightCtrl, 1);
    assert!(translate(&mut state, KeyLeftCtrl, 0).is_empty());
    assert_eq!(
        translate(&mut state, KeyRightCtrl, 0),
        [
            shortcut_key_input(1, KeyBackspace as u32, 0),
            shortcut_key_input(1, KeyLeftAlt as u32, 0),
        ]
    );
    assert_eq!(
        translate(&mut state, KeyBackspace, 1),
        [shortcut_key_input(1, KeyBackspace as u32, 1)]
    );
    assert_eq!(
        translate(&mut state, KeyBackspace, 0),
        [shortcut_key_input(1, KeyBackspace as u32, 0)]
    );
}

#[test]
fn deferred_file_paste_preserves_the_previous_word_navigation_release() {
    let mut state = enabled();
    translate(&mut state, KeyLeftCtrl, 1);
    translate(&mut state, KeyRight, 1);
    let mut events = translate(&mut state, KeyV, 1);
    assert_eq!(state.take_action(), Some(ClipboardShortcutAction::Paste));
    state.defer_paste(&mut events);
    assert_eq!(
        events,
        [
            shortcut_key_input(1, KeyRight as u32, 0),
            shortcut_key_input(1, KeyLeftAlt as u32, 0),
        ]
    );
    for (key, down) in [(KeyRight, 0), (KeyV, 1), (KeyV, 0), (KeyLeftCtrl, 0)] {
        assert!(translate(&mut state, key, down).is_empty());
    }
    assert!(state.active.is_none());
    assert!(state.take_action().is_none());
}

#[test]
fn releasing_control_first_does_not_repeat_copy_or_paste() {
    for key in [KeyC, KeyV] {
        let mut state = enabled();
        translate(&mut state, KeyLeftCtrl, 1);
        translate(&mut state, key, 1);
        assert!(state.take_action().is_some());
        assert_eq!(
            translate(&mut state, KeyLeftCtrl, 0),
            [
                shortcut_key_input(1, key as u32, 0),
                shortcut_key_input(1, KeyLeftMeta as u32, 0),
            ]
        );
        assert_eq!(
            translate(&mut state, key, 1),
            [shortcut_key_input(1, key as u32, 1)]
        );
        assert!(state.take_action().is_none());
        assert_eq!(
            translate(&mut state, key, 0),
            [shortcut_key_input(1, key as u32, 0)]
        );
    }
}

#[test]
fn control_and_shift_select_words_then_return_to_regular_copy() {
    for order in [[KeyLeftCtrl, KeyRightShift], [KeyRightShift, KeyLeftCtrl]] {
        let mut state = enabled();
        let mut held = std::collections::BTreeSet::new();
        for (key, down) in [
            (order[0], 1),
            (order[1], 1),
            (KeyRight, 1),
            (KeyRight, 0),
            (KeyRightShift, 0),
            (KeyC, 1),
            (KeyC, 0),
            (KeyLeftCtrl, 0),
        ] {
            for event in translate(&mut state, key, down) {
                let protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Key {
                    key, state, ..
                }) = event
                else {
                    panic!()
                };
                if state == 0 {
                    assert!(held.remove(&key));
                } else {
                    assert!(held.insert(key));
                }
            }
            if key == KeyRight && down == 1 {
                assert_eq!(
                    held,
                    [KeyRightShift as u32, KeyLeftAlt as u32, KeyRight as u32].into()
                );
            }
            if key == KeyC && down == 1 {
                assert_eq!(held, [KeyLeftMeta as u32, KeyC as u32].into());
                assert_eq!(state.take_action(), Some(ClipboardShortcutAction::Copy));
            }
        }
        assert!(held.is_empty());
    }
}

#[test]
fn redo_and_navigation_release_synthetic_keys_on_disconnect() {
    let mut state = enabled();
    translate(&mut state, KeyLeftCtrl, 1);
    let redo = translate(&mut state, KeyY, 1);
    for code in [KeyLeftShift, KeyLeftMeta, KeyZ] {
        assert!(redo.contains(&shortcut_key_input(1, code as u32, 1)));
    }
    let released = state.release_all();
    for code in [KeyLeftShift, KeyLeftMeta, KeyZ] {
        assert!(released.contains(&shortcut_key_input(0, code as u32, 0)));
    }
    assert!(state.active.is_none());
}

#[test]
fn disabled_mode_other_keys_and_altgr_are_untouched() {
    for (enabled, key, alt) in [
        (false, KeyA, false),
        (true, KeySpace, false),
        (true, KeyA, true),
    ] {
        let mut state = ClipboardShortcutState {
            windows_text_shortcuts: enabled,
            ..Default::default()
        };
        translate(&mut state, KeyLeftCtrl, 1);
        if alt {
            translate(&mut state, KeyRightalt, 1);
        }
        let pressed = translate(&mut state, key, 1);
        assert!(pressed.contains(&shortcut_key_input(1, key as u32, 1)));
        assert!(state.active.is_none());
    }
}
