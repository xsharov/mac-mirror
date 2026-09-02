const SHORTCUT_KEY_C: u32 = input_event::scancode::Linux::KeyC as u32;
const SHORTCUT_KEY_V: u32 = input_event::scancode::Linux::KeyV as u32;
const SHORTCUT_LEFT_CONTROL: u32 = input_event::scancode::Linux::KeyLeftCtrl as u32;
const SHORTCUT_RIGHT_CONTROL: u32 = input_event::scancode::Linux::KeyRightCtrl as u32;
const SHORTCUT_LEFT_SHIFT: u32 = input_event::scancode::Linux::KeyLeftShift as u32;
const SHORTCUT_RIGHT_SHIFT: u32 = input_event::scancode::Linux::KeyRightShift as u32;
const SHORTCUT_LEFT_ALT: u32 = input_event::scancode::Linux::KeyLeftAlt as u32;
const SHORTCUT_RIGHT_ALT: u32 = input_event::scancode::Linux::KeyRightalt as u32;
const SHORTCUT_LEFT_META: u32 = input_event::scancode::Linux::KeyLeftMeta as u32;
const SHORTCUT_RIGHT_META: u32 = input_event::scancode::Linux::KeyRightmeta as u32;

const SHORTCUT_CONTROL_MASK: u16 = 0b0000_0000_0000_0011;
const SHORTCUT_SHIFT_MASK: u16 = 0b0000_0000_0000_1100;
const SHORTCUT_ALT_MASK: u16 = 0b0000_0000_0011_0000;
const SHORTCUT_META_MASK: u16 = 0b0000_0000_1100_0000;
const SHORTCUT_ACCELERATOR_MASK: u16 = SHORTCUT_CONTROL_MASK
    | SHORTCUT_SHIFT_MASK
    | SHORTCUT_ALT_MASK
    | SHORTCUT_META_MASK;
const SHORTCUT_XKB_CONTROL_MASK: u32 = 1 << 2;
const SHORTCUT_XKB_META_MASK: u32 = 1 << 6;

#[derive(Default)]
struct ClipboardShortcutState {
    pressed_modifiers: u16,
    forwarded_modifiers: u16,
    pending_modifiers: u16,
    consumed_modifiers: u16,
    pending_snapshot: Option<protocol::KeyboardEvent>,
    active: Option<ActiveShortcut>,
}

#[derive(Clone, Copy)]
struct ActiveShortcut {
    key: u32,
    source: ShortcutModifier,
    pending_source: u16,
    consumed_source: u16,
    forwarded_source: u16,
}

fn translate_clipboard_shortcut(
    state: &mut ClipboardShortcutState,
    event: protocol::InputEvent,
    shortcuts: ClipboardShortcuts,
) -> Vec<protocol::InputEvent> {
    state.translate(event, shortcuts, native_shortcut_modifier())
}

impl ClipboardShortcutState {
    fn translate(
        &mut self,
        event: protocol::InputEvent,
        shortcuts: ClipboardShortcuts,
        native: ShortcutModifier,
    ) -> Vec<protocol::InputEvent> {
        match event {
            protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Key {
                time,
                key,
                state,
            }) => self.translate_key(time, key, state, shortcuts, native),
            protocol::InputEvent::Keyboard(event @ protocol::KeyboardEvent::Modifiers { .. }) => {
                self.translate_modifiers(event, native)
            }
            protocol::InputEvent::Pointer(protocol::PointerEvent::Motion { .. }) => vec![event],
            protocol::InputEvent::Pointer(pointer) => {
                let mut events = self.finish(0, native);
                events.extend(self.flush_suppressed(0));
                events.push(protocol::InputEvent::Pointer(pointer));
                events
            }
        }
    }

    fn translate_modifiers(
        &mut self,
        event: protocol::KeyboardEvent,
        native: ShortcutModifier,
    ) -> Vec<protocol::InputEvent> {
        if let Some(active) = self.active {
            let protocol::KeyboardEvent::Modifiers {
                depressed,
                latched,
                locked,
                group,
            } = event
            else {
                return Vec::new();
            };
            return vec![protocol::InputEvent::Keyboard(
                protocol::KeyboardEvent::Modifiers {
                    depressed: remap_shortcut_xkb_mask(depressed, active.source, native),
                    latched,
                    locked,
                    group,
                },
            )];
        }
        if self.suppressed_modifiers() != 0 {
            self.pending_snapshot = Some(event);
            return Vec::new();
        }
        vec![protocol::InputEvent::Keyboard(event)]
    }

    fn translate_key(
        &mut self,
        time: u32,
        key: u32,
        state: u8,
        shortcuts: ClipboardShortcuts,
        native: ShortcutModifier,
    ) -> Vec<protocol::InputEvent> {
        if let Some((bit, modifier)) = shortcut_modifier_key(key) {
            return self.translate_modifier_key(
                time, key, state, bit, modifier, shortcuts, native,
            );
        }

        if self.active.is_some_and(|active| active.key == key) {
            if state == 0 {
                let mut events = vec![shortcut_key_input(time, key, state)];
                events.extend(self.finish(time, native));
                return events;
            }
            return vec![shortcut_key_input(time, key, state)];
        }

        let mut events = self.finish(time, native);
        if state != 0 {
            let source = match key {
                SHORTCUT_KEY_C => Some(shortcuts.copy),
                SHORTCUT_KEY_V => Some(shortcuts.paste),
                _ => None,
            };
            if let Some(source) = source {
                if source != native && self.matches(source) {
                    events.extend(self.start(time, key, source, native));
                    return events;
                }
            }
        }
        events.extend(self.flush_suppressed(time));
        events.push(shortcut_key_input(time, key, state));
        events
    }

    #[allow(clippy::too_many_arguments)]
    fn translate_modifier_key(
        &mut self,
        time: u32,
        key: u32,
        state: u8,
        bit: u16,
        modifier: Option<ShortcutModifier>,
        shortcuts: ClipboardShortcuts,
        native: ShortcutModifier,
    ) -> Vec<protocol::InputEvent> {
        let active_source = self.active.map(|active| active.source);
        let mut events = if active_source.is_some() && modifier != active_source {
            self.finish(time, native)
        } else {
            Vec::new()
        };
        let was_pressed = self.pressed_modifiers & bit != 0;
        if state == 0 {
            self.pressed_modifiers &= !bit;
        } else {
            self.pressed_modifiers |= bit;
        }

        if active_source.is_some() && modifier == active_source {
            if let Some(active) = self.active.as_mut() {
                if state == 0 {
                    active.pending_source &= !bit;
                    active.consumed_source &= !bit;
                    active.forwarded_source &= !bit;
                } else if !was_pressed {
                    active.consumed_source |= bit;
                }
            }
            return events;
        }

        if state == 0 {
            if self.pending_modifiers & bit != 0 {
                self.pending_modifiers &= !bit;
                self.pending_snapshot = None;
                events.push(shortcut_key_input(time, key, 1));
                events.push(shortcut_key_input(time, key, 0));
            } else if self.consumed_modifiers & bit != 0 {
                self.consumed_modifiers &= !bit;
            } else {
                self.forwarded_modifiers &= !bit;
                events.push(shortcut_key_input(time, key, state));
            }
            return events;
        }

        if is_shortcut_candidate(modifier, shortcuts, native) {
            if self.forwarded_modifiers & bit == 0 {
                self.pending_modifiers |= bit;
                return events;
            }
        } else {
            events.extend(self.flush_suppressed(time));
        }
        self.forwarded_modifiers |= bit;
        events.push(shortcut_key_input(time, key, state));
        events
    }

    fn matches(&self, modifier: ShortcutModifier) -> bool {
        let expected = shortcut_modifier_mask(modifier);
        self.pressed_modifiers & expected != 0
            && self.pressed_modifiers & SHORTCUT_ACCELERATOR_MASK & !expected == 0
    }

    fn start(
        &mut self,
        time: u32,
        key: u32,
        source: ShortcutModifier,
        native: ShortcutModifier,
    ) -> Vec<protocol::InputEvent> {
        let source_mask = self.pressed_modifiers & shortcut_modifier_mask(source);
        let pending_source = self.pending_modifiers & source_mask;
        let consumed_source = self.consumed_modifiers & source_mask;
        let forwarded_source = self.forwarded_modifiers & source_mask;
        self.pending_modifiers &= !source_mask;
        self.consumed_modifiers &= !source_mask;
        self.forwarded_modifiers &= !source_mask;
        self.pending_snapshot = None;
        let mut events = shortcut_modifier_events(time, forwarded_source, 0);
        events.push(shortcut_key_input(
            time,
            shortcut_left_modifier_key(native),
            1,
        ));
        events.push(shortcut_key_input(time, key, 1));
        self.active = Some(ActiveShortcut {
            key,
            source,
            pending_source,
            consumed_source,
            forwarded_source,
        });
        events
    }

    fn finish(&mut self, time: u32, native: ShortcutModifier) -> Vec<protocol::InputEvent> {
        let Some(active) = self.active.take() else {
            return Vec::new();
        };
        let mut events = vec![shortcut_key_input(
            time,
            shortcut_left_modifier_key(native),
            0,
        )];
        let held = self.pressed_modifiers & shortcut_modifier_mask(active.source);
        let restore = active.forwarded_source & held;
        self.forwarded_modifiers |= restore;
        self.consumed_modifiers |=
            (active.pending_source | active.consumed_source) & held;
        events.extend(shortcut_modifier_events(time, restore, 1));
        events
    }

    fn flush_suppressed(&mut self, time: u32) -> Vec<protocol::InputEvent> {
        let mask = self.suppressed_modifiers() & self.pressed_modifiers;
        self.pending_modifiers &= !mask;
        self.consumed_modifiers &= !mask;
        self.forwarded_modifiers |= mask;
        let mut events = shortcut_modifier_events(time, mask, 1);
        if let Some(snapshot) = self.pending_snapshot.take() {
            events.push(protocol::InputEvent::Keyboard(snapshot));
        }
        events
    }

    fn suppressed_modifiers(&self) -> u16 {
        self.pending_modifiers | self.consumed_modifiers
    }

    fn release_all(&mut self) -> Vec<protocol::InputEvent> {
        let mut events = Vec::new();
        if self.active.take().is_some() {
            events.push(shortcut_key_input(
                0,
                shortcut_left_modifier_key(native_shortcut_modifier()),
                0,
            ));
        }
        events.extend(shortcut_modifier_events(
            0,
            self.forwarded_modifiers,
            0,
        ));
        events.push(protocol::InputEvent::Keyboard(
            protocol::KeyboardEvent::Modifiers {
                depressed: 0,
                latched: 0,
                locked: 0,
                group: 0,
            },
        ));
        *self = Self::default();
        events
    }
}

fn is_shortcut_candidate(
    modifier: Option<ShortcutModifier>,
    shortcuts: ClipboardShortcuts,
    native: ShortcutModifier,
) -> bool {
    modifier.is_some_and(|modifier| {
        modifier != native && (shortcuts.copy == modifier || shortcuts.paste == modifier)
    })
}

fn shortcut_modifier_key(key: u32) -> Option<(u16, Option<ShortcutModifier>)> {
    match key {
        SHORTCUT_LEFT_CONTROL => Some((1 << 0, Some(ShortcutModifier::Control))),
        SHORTCUT_RIGHT_CONTROL => Some((1 << 1, Some(ShortcutModifier::Control))),
        SHORTCUT_LEFT_SHIFT => Some((1 << 2, None)),
        SHORTCUT_RIGHT_SHIFT => Some((1 << 3, None)),
        SHORTCUT_LEFT_ALT => Some((1 << 4, None)),
        SHORTCUT_RIGHT_ALT => Some((1 << 5, None)),
        SHORTCUT_LEFT_META => Some((1 << 6, Some(ShortcutModifier::Meta))),
        SHORTCUT_RIGHT_META => Some((1 << 7, Some(ShortcutModifier::Meta))),
        _ => None,
    }
}

fn shortcut_modifier_mask(modifier: ShortcutModifier) -> u16 {
    match modifier {
        ShortcutModifier::Control => SHORTCUT_CONTROL_MASK,
        ShortcutModifier::Meta => SHORTCUT_META_MASK,
    }
}

fn shortcut_left_modifier_key(modifier: ShortcutModifier) -> u32 {
    match modifier {
        ShortcutModifier::Control => SHORTCUT_LEFT_CONTROL,
        ShortcutModifier::Meta => SHORTCUT_LEFT_META,
    }
}

fn shortcut_modifier_events(time: u32, mask: u16, state: u8) -> Vec<protocol::InputEvent> {
    [
        (1 << 0, SHORTCUT_LEFT_CONTROL),
        (1 << 1, SHORTCUT_RIGHT_CONTROL),
        (1 << 2, SHORTCUT_LEFT_SHIFT),
        (1 << 3, SHORTCUT_RIGHT_SHIFT),
        (1 << 4, SHORTCUT_LEFT_ALT),
        (1 << 5, SHORTCUT_RIGHT_ALT),
        (1 << 6, SHORTCUT_LEFT_META),
        (1 << 7, SHORTCUT_RIGHT_META),
    ]
    .into_iter()
    .filter(|(bit, _)| mask & bit != 0)
    .map(|(_, key)| shortcut_key_input(time, key, state))
    .collect()
}

fn shortcut_key_input(time: u32, key: u32, state: u8) -> protocol::InputEvent {
    protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Key { time, key, state })
}

fn remap_shortcut_xkb_mask(
    depressed: u32,
    source: ShortcutModifier,
    native: ShortcutModifier,
) -> u32 {
    let source = shortcut_xkb_mask(source);
    let native = shortcut_xkb_mask(native);
    (depressed & !source) | native
}

fn shortcut_xkb_mask(modifier: ShortcutModifier) -> u32 {
    match modifier {
        ShortcutModifier::Control => SHORTCUT_XKB_CONTROL_MASK,
        ShortcutModifier::Meta => SHORTCUT_XKB_META_MASK,
    }
}

#[cfg(target_os = "macos")]
const fn native_shortcut_modifier() -> ShortcutModifier {
    ShortcutModifier::Meta
}

#[cfg(not(target_os = "macos"))]
const fn native_shortcut_modifier() -> ShortcutModifier {
    ShortcutModifier::Control
}

#[cfg(test)]
mod tests {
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
        let source_snapshot = protocol::InputEvent::Keyboard(
            protocol::KeyboardEvent::Modifiers {
                depressed: SHORTCUT_XKB_CONTROL_MASK,
                latched: 0,
                locked: 0,
                group: 0,
            },
        );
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
}
