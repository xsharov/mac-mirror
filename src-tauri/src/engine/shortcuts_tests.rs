use super::*;

fn shortcuts(modifier: ShortcutModifier) -> ClipboardShortcuts {
    ClipboardShortcuts {
        copy: modifier,
        paste: modifier,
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
    let source_snapshot =
        protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Modifiers {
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
