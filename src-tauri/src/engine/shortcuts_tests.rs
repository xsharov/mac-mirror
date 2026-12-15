use super::*;

fn shortcuts(modifier: ShortcutModifier) -> ClipboardShortcuts {
    ClipboardShortcuts {
        copy: modifier,
        paste: modifier,
    }
}

#[test]
fn swap_is_symmetric_for_both_sides_and_every_modifier_snapshot() {
    for (a, b) in [
        (SHORTCUT_LEFT_CONTROL, SHORTCUT_LEFT_META),
        (SHORTCUT_RIGHT_CONTROL, SHORTCUT_RIGHT_META),
    ] {
        for state in [0, 1, 2] {
            let ctrl = shortcut_key_input(91, a, state);
            let meta = shortcut_key_input(91, b, state);
            assert_eq!(swap_command_control(ctrl), meta);
            assert_eq!(swap_command_control(meta), ctrl);
        }
    }
    let masks = |depressed, latched, locked| {
        protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Modifiers {
            depressed,
            latched,
            locked,
            group: 3,
        })
    };
    let a = masks(5, 72, 6);
    let b = masks(65, 12, 66);
    assert_eq!(swap_command_control(a), b);
    assert_eq!(swap_command_control(b), a);
    let both = masks(0, 68, u32::MAX);
    assert_eq!(swap_command_control(both), both);
}

#[test]
fn swapped_control_backspace_deletes_words_and_restores_command_on_mac() {
    use input_event::scancode::Linux::*;
    let key = |code, state| shortcut_key_input(1, code as u32, state);
    for (ctrl, command, windows_text_shortcuts) in [
        (KeyLeftCtrl, KeyLeftMeta, false),
        (KeyRightCtrl, KeyRightmeta, true),
    ] {
        let settings = AppSettings {
            swap_command_control: true,
            windows_text_shortcuts,
            ..Default::default()
        };
        let mut receiver = ReceivingState::new(DeviceId::new(), 1, 1);
        let mut send = |code, state| {
            receiver.translate_input_for(key(code, state), &settings, ShortcutModifier::Meta)
        };
        assert_eq!(send(ctrl, 1), [key(command, 1)]);
        assert_eq!(
            send(KeyBackspace, 1),
            [key(command, 0), key(KeyLeftAlt, 1), key(KeyBackspace, 1)]
        );
        for repeat in [1, 2] {
            assert_eq!(send(KeyBackspace, repeat), [key(KeyBackspace, repeat)]);
        }
        assert_eq!(
            send(KeyBackspace, 0),
            [key(KeyBackspace, 0), key(KeyLeftAlt, 0), key(command, 1)]
        );
        assert_eq!(send(KeyT, 1), [key(KeyT, 1)]);
        assert_eq!(send(KeyT, 0), [key(KeyT, 0)]);
        send(KeyBackspace, 1);
        assert_eq!(send(ctrl, 0), [key(KeyBackspace, 0), key(KeyLeftAlt, 0)]);
        assert_eq!(send(KeyBackspace, 1), [key(KeyBackspace, 1)]);
        assert_eq!(send(KeyBackspace, 0), [key(KeyBackspace, 0)]);
    }
}

#[test]
fn swapped_word_deletion_is_limited_to_control_on_mac() {
    use ShortcutModifier::{Control, Meta};
    use input_event::scancode::Linux::*;
    for (native, swap_command_control, held, forwarded) in [
        (Meta, false, KeyLeftMeta, KeyLeftMeta),
        (Meta, true, KeyLeftMeta, KeyLeftCtrl),
        (Meta, true, KeyLeftShift, KeyLeftShift),
        (Control, true, KeyLeftCtrl, KeyLeftMeta),
        (Control, true, KeyLeftMeta, KeyLeftCtrl),
    ] {
        let settings = AppSettings {
            swap_command_control,
            windows_layout_switch: false,
            ..Default::default()
        };
        let mut receiver = ReceivingState::new(DeviceId::new(), 1, 1);
        let mut send = |event| receiver.translate_input_for(event, &settings, native);
        assert_eq!(
            send(shortcut_key_input(1, held as u32, 1)),
            [shortcut_key_input(1, forwarded as u32, 1)]
        );
        for state in [1, 0] {
            let backspace = shortcut_key_input(2, KeyBackspace as u32, state);
            assert_eq!(send(backspace), [backspace]);
        }
    }
}

#[test]
fn full_swap_applies_once_and_preserves_held_modifiers_for_clicks_and_deferred_paste() {
    use input_event::scancode::Linux;
    let native = native_shortcut_modifier();
    let (from, to, other) = match native {
        ShortcutModifier::Meta => (
            SHORTCUT_RIGHT_CONTROL,
            SHORTCUT_RIGHT_META,
            ShortcutModifier::Control,
        ),
        ShortcutModifier::Control => (
            SHORTCUT_RIGHT_META,
            SHORTCUT_RIGHT_CONTROL,
            ShortcutModifier::Meta,
        ),
    };
    let settings = AppSettings {
        swap_command_control: true,
        windows_text_shortcuts: true,
        clipboard_shortcuts: shortcuts(other),
        ..Default::default()
    };
    let mut r = ReceivingState::new(DeviceId::new(), 1, 1);
    assert_eq!(
        r.translate_input(shortcut_key_input(1, from, 1), &settings),
        [shortcut_key_input(1, to, 1)]
    );
    for key in [
        Linux::KeyLeft,
        Linux::KeyY,
        Linux::KeyT,
        Linux::KeyC,
        Linux::KeyV,
    ] {
        let event = shortcut_key_input(2, key as u32, 1);
        let mut events = r.translate_input(event, &settings);
        assert_eq!(events, [event]);
        let action = r.shortcut_state.take_action();
        if key == Linux::KeyV {
            assert_eq!(action, Some(ClipboardShortcutAction::Paste));
            r.shortcut_state.defer_paste(&mut events);
            assert!(events.is_empty());
            assert_eq!(
                r.shortcut_state.paste_events(),
                [
                    shortcut_key_input(0, SHORTCUT_KEY_V, 1),
                    shortcut_key_input(0, SHORTCUT_KEY_V, 0)
                ]
            );
        } else {
            assert_eq!(
                action,
                (key == Linux::KeyC).then_some(ClipboardShortcutAction::Copy)
            );
        }
        let up = shortcut_key_input(3, key as u32, 0);
        assert_eq!(
            r.translate_input(up, &settings).is_empty(),
            key == Linux::KeyV
        );
    }
    let click = protocol::InputEvent::Pointer(protocol::PointerEvent::Button {
        time: 4,
        button: input_event::BTN_LEFT,
        state: 1,
    });
    assert_eq!(r.translate_input(click, &settings), [click]);
    assert_eq!(
        r.translate_input(shortcut_key_input(5, from, 0), &settings),
        [shortcut_key_input(5, to, 0)]
    );
    assert_eq!(r.shortcut_state.paste_events().len(), 4);
    assert_eq!(
        r.translate_input(shortcut_key_input(6, to, 1), &settings),
        [shortcut_key_input(6, from, 1)]
    );
    let c = shortcut_key_input(7, SHORTCUT_KEY_C, 1);
    assert_eq!(r.translate_input(c, &settings), [c]);
    assert_eq!(r.shortcut_state.take_action(), None);
    assert_eq!(
        r.shortcut_state.release_all()[0],
        shortcut_key_input(0, from, 0)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn full_swap_leaves_the_synthetic_layout_switch_as_control_space() {
    let settings = AppSettings {
        swap_command_control: true,
        windows_layout_switch: true,
        ..Default::default()
    };
    let mut r = ReceivingState::new(DeviceId::new(), 1, 1);
    assert!(
        r.translate_input(shortcut_key_input(1, LEFT_ALT, 1), &settings)
            .is_empty()
    );
    assert_eq!(
        r.translate_input(shortcut_key_input(2, LEFT_SHIFT, 1), &settings),
        layout_shortcut(2)
    );
    for held in [SHORTCUT_LEFT_CONTROL, SHORTCUT_LEFT_META] {
        let mut r = ReceivingState::new(DeviceId::new(), 1, 1);
        r.translate_input(shortcut_key_input(1, held, 1), &settings);
        for key in [LEFT_SHIFT, LEFT_ALT] {
            let down = shortcut_key_input(2, key, 1);
            assert_eq!(r.translate_input(down, &settings), [down]);
        }
    }
}

#[test]
fn remaps_control_copy_to_meta_without_forwarding_control() {
    let mut state = ClipboardShortcutState::default();
    let settings = shortcuts(ShortcutModifier::Control);

    assert!(
        state
            .translate(
                shortcut_key_input(1, SHORTCUT_LEFT_CONTROL, 1),
                settings,
                ShortcutModifier::Meta
            )
            .is_empty()
    );
    assert_eq!(
        state.translate(
            shortcut_key_input(2, SHORTCUT_KEY_C, 1),
            settings,
            ShortcutModifier::Meta
        ),
        vec![
            shortcut_key_input(2, SHORTCUT_LEFT_META, 1),
            shortcut_key_input(2, SHORTCUT_KEY_C, 1),
        ]
    );
    assert_eq!(
        state.translate(
            shortcut_key_input(3, SHORTCUT_KEY_C, 0),
            settings,
            ShortcutModifier::Meta
        ),
        vec![
            shortcut_key_input(3, SHORTCUT_KEY_C, 0),
            shortcut_key_input(3, SHORTCUT_LEFT_META, 0),
        ]
    );
    assert!(
        state
            .translate(
                shortcut_key_input(4, SHORTCUT_LEFT_CONTROL, 0),
                settings,
                ShortcutModifier::Meta
            )
            .is_empty()
    );
}

#[test]
fn remaps_meta_paste_to_control_without_forwarding_meta() {
    let mut state = ClipboardShortcutState::default();
    let settings = shortcuts(ShortcutModifier::Meta);
    state.translate(
        shortcut_key_input(1, SHORTCUT_RIGHT_META, 1),
        settings,
        ShortcutModifier::Control,
    );

    assert_eq!(
        state.translate(
            shortcut_key_input(2, SHORTCUT_KEY_V, 1),
            settings,
            ShortcutModifier::Control
        ),
        vec![
            shortcut_key_input(2, SHORTCUT_LEFT_CONTROL, 1),
            shortcut_key_input(2, SHORTCUT_KEY_V, 1),
        ]
    );
}

#[test]
fn leaves_native_shortcuts_unchanged() {
    let mut state = ClipboardShortcutState::default();
    let settings = shortcuts(ShortcutModifier::Control);

    assert_eq!(
        state.translate(
            shortcut_key_input(1, SHORTCUT_LEFT_CONTROL, 1),
            settings,
            ShortcutModifier::Control,
        ),
        vec![shortcut_key_input(1, SHORTCUT_LEFT_CONTROL, 1)]
    );
    assert_eq!(
        state.translate(
            shortcut_key_input(2, SHORTCUT_KEY_C, 1),
            settings,
            ShortcutModifier::Control
        ),
        vec![shortcut_key_input(2, SHORTCUT_KEY_C, 1)]
    );
    assert_eq!(state.take_action(), Some(ClipboardShortcutAction::Copy));
}

#[test]
fn reports_paste_once_without_repeating() {
    let mut state = ClipboardShortcutState::default();
    let settings = shortcuts(ShortcutModifier::Meta);
    state.translate(
        shortcut_key_input(1, SHORTCUT_LEFT_META, 1),
        settings,
        ShortcutModifier::Control,
    );
    state.translate(
        shortcut_key_input(2, SHORTCUT_KEY_V, 1),
        settings,
        ShortcutModifier::Control,
    );
    assert_eq!(state.take_action(), Some(ClipboardShortcutAction::Paste));
    state.translate(
        shortcut_key_input(3, SHORTCUT_KEY_V, 2),
        settings,
        ShortcutModifier::Control,
    );
    assert_eq!(state.take_action(), None);
}

#[test]
fn flushes_a_pending_modifier_for_other_keys() {
    let mut state = ClipboardShortcutState::default();
    let settings = shortcuts(ShortcutModifier::Control);
    let key_x = input_event::scancode::Linux::KeyX as u32;
    state.translate(
        shortcut_key_input(1, SHORTCUT_LEFT_CONTROL, 1),
        settings,
        ShortcutModifier::Meta,
    );

    assert_eq!(
        state.translate(
            shortcut_key_input(2, key_x, 1),
            settings,
            ShortcutModifier::Meta
        ),
        vec![
            shortcut_key_input(2, SHORTCUT_LEFT_CONTROL, 1),
            shortcut_key_input(2, key_x, 1),
        ]
    );
}

#[test]
fn does_not_match_a_shortcut_with_an_extra_modifier() {
    let mut state = ClipboardShortcutState::default();
    let settings = shortcuts(ShortcutModifier::Control);
    state.translate(
        shortcut_key_input(1, SHORTCUT_LEFT_CONTROL, 1),
        settings,
        ShortcutModifier::Meta,
    );
    state.translate(
        shortcut_key_input(2, SHORTCUT_LEFT_SHIFT, 1),
        settings,
        ShortcutModifier::Meta,
    );

    assert_eq!(
        state.translate(
            shortcut_key_input(3, SHORTCUT_KEY_C, 1),
            settings,
            ShortcutModifier::Meta
        ),
        vec![shortcut_key_input(3, SHORTCUT_KEY_C, 1)]
    );
}

#[test]
fn remaps_modifier_snapshots_while_a_shortcut_is_active() {
    let mut state = ClipboardShortcutState::default();
    let settings = shortcuts(ShortcutModifier::Control);
    state.translate(
        shortcut_key_input(1, SHORTCUT_LEFT_CONTROL, 1),
        settings,
        ShortcutModifier::Meta,
    );
    let source_snapshot = protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Modifiers {
        depressed: SHORTCUT_XKB_CONTROL_MASK,
        latched: 0,
        locked: 0,
        group: 0,
    });
    assert!(
        state
            .translate(source_snapshot, settings, ShortcutModifier::Meta)
            .is_empty()
    );
    state.translate(
        shortcut_key_input(2, SHORTCUT_KEY_C, 1),
        settings,
        ShortcutModifier::Meta,
    );

    assert_eq!(
        state.translate(source_snapshot, settings, ShortcutModifier::Meta),
        vec![protocol::InputEvent::Keyboard(
            protocol::KeyboardEvent::Modifiers {
                depressed: SHORTCUT_XKB_META_MASK,
                latched: 0,
                locked: 0,
                group: 0,
            }
        )]
    );
}
