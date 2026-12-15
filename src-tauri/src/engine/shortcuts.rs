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
const SHORTCUT_ACCELERATOR_MASK: u16 =
    SHORTCUT_CONTROL_MASK | SHORTCUT_SHIFT_MASK | SHORTCUT_ALT_MASK | SHORTCUT_META_MASK;
const SHORTCUT_XKB_CONTROL_MASK: u32 = 1 << 2;
const SHORTCUT_XKB_META_MASK: u32 = 1 << 6;

#[derive(Default)]
struct ClipboardShortcutState {
    windows_text_shortcuts: bool,
    swapped_mac_control: bool,
    pressed_modifiers: u16,
    forwarded_modifiers: u16,
    pending_modifiers: u16,
    consumed_modifiers: u16,
    pending_snapshot: Option<protocol::KeyboardEvent>,
    active: Option<ActiveShortcut>,
    released_early: HashSet<u32>,
    deferred_paste_key: bool,
    action: Option<ClipboardShortcutAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipboardShortcutAction {
    Copy,
    Paste,
}

#[derive(Clone, Copy)]
struct ActiveShortcut {
    key: u32,
    target: ShortcutTarget,
    source: ShortcutModifier,
    pending_source: u16,
    consumed_source: u16,
    forwarded_source: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct ShortcutTarget {
    key: u32,
    modifiers: u16,
}

impl ShortcutTarget {
    fn new(key: u32, modifier: u32) -> Self {
        Self {
            key,
            modifiers: shortcut_modifier_key(modifier).unwrap().0,
        }
    }

    fn xkb_mask(self) -> u32 {
        let mut mask = 0;
        for (keys, xkb) in [
            (SHORTCUT_SHIFT_MASK, 1),
            (SHORTCUT_CONTROL_MASK, SHORTCUT_XKB_CONTROL_MASK),
            (SHORTCUT_ALT_MASK, 1 << 3),
            (SHORTCUT_META_MASK, SHORTCUT_XKB_META_MASK),
        ] {
            if self.modifiers & keys != 0 {
                mask |= xkb;
            }
        }
        mask
    }
}

fn swap_command_control(mut event: protocol::InputEvent) -> protocol::InputEvent {
    use protocol::{
        InputEvent::Keyboard,
        KeyboardEvent::{Key, Modifiers},
    };
    match &mut event {
        Keyboard(Key { key, .. }) => {
            *key = match *key {
                SHORTCUT_LEFT_CONTROL => SHORTCUT_LEFT_META,
                SHORTCUT_RIGHT_CONTROL => SHORTCUT_RIGHT_META,
                SHORTCUT_LEFT_META => SHORTCUT_LEFT_CONTROL,
                SHORTCUT_RIGHT_META => SHORTCUT_RIGHT_CONTROL,
                other => other,
            };
        }
        Keyboard(Modifiers {
            depressed,
            latched,
            locked,
            ..
        }) => {
            for mask in [depressed, latched, locked] {
                if (*mask & SHORTCUT_XKB_CONTROL_MASK != 0) != (*mask & SHORTCUT_XKB_META_MASK != 0)
                {
                    *mask ^= SHORTCUT_XKB_CONTROL_MASK | SHORTCUT_XKB_META_MASK;
                }
            }
        }
        _ => {}
    }
    event
}

impl ReceivingState {
    fn translate_input(
        &mut self,
        event: protocol::InputEvent,
        settings: &AppSettings,
    ) -> Vec<protocol::InputEvent> {
        self.translate_input_for(event, settings, native_shortcut_modifier())
    }

    fn translate_input_for(
        &mut self,
        event: protocol::InputEvent,
        settings: &AppSettings,
        native: ShortcutModifier,
    ) -> Vec<protocol::InputEvent> {
        let (event, shortcuts) = if settings.swap_command_control {
            (
                swap_command_control(event),
                ClipboardShortcuts {
                    copy: native,
                    paste: native,
                },
            )
        } else {
            (event, settings.clipboard_shortcuts)
        };
        let mac = native == ShortcutModifier::Meta;
        self.shortcut_state.swapped_mac_control = mac && settings.swap_command_control;
        self.shortcut_state.windows_text_shortcuts =
            mac && settings.windows_text_shortcuts && !settings.swap_command_control;
        translate_layout_input(&mut self.layout_switch, event, settings)
            .into_iter()
            .flat_map(|event| self.shortcut_state.translate(event, shortcuts, native))
            .collect()
    }
}

impl ClipboardShortcutState {
    fn text_target(&self, key: u32) -> Option<ShortcutTarget> {
        use input_event::scancode::Linux::*;
        if !self.windows_text_shortcuts
            || self.pressed_modifiers & SHORTCUT_CONTROL_MASK == 0
            || self.pressed_modifiers & (SHORTCUT_META_MASK | SHORTCUT_ALT_MASK) != 0
        {
            return None;
        }
        let shift = self.pressed_modifiers & SHORTCUT_SHIFT_MASK != 0;
        let command = |key| ShortcutTarget::new(key, SHORTCUT_LEFT_META);
        match input_event::scancode::Linux::try_from(key).ok()? {
            KeyLeft | KeyRight | KeyUp | KeyDown => {
                Some(ShortcutTarget::new(key, SHORTCUT_LEFT_ALT))
            }
            KeyHome => Some(command(KeyUp as u32)),
            KeyEnd => Some(command(KeyDown as u32)),
            KeyZ => Some(command(key)),
            _ if shift => None,
            KeyA | KeyX | KeyF | KeyB | KeyI | KeyU | KeyK => Some(command(key)),
            KeyBackspace => Some(ShortcutTarget::new(key, SHORTCUT_LEFT_ALT)),
            KeyY => {
                let mut target = command(KeyZ as u32);
                target.modifiers |= shortcut_modifier_key(SHORTCUT_LEFT_SHIFT).unwrap().0;
                Some(target)
            }
            _ => None,
        }
    }

    fn take_action(&mut self) -> Option<ClipboardShortcutAction> {
        self.action.take()
    }

    fn defer_paste(&mut self, events: &mut Vec<protocol::InputEvent>) {
        self.deferred_paste_key = true;
        events.retain(|event| {
            !matches!(
                event,
                protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Key {
                    key: SHORTCUT_KEY_V,
                    state: 1,
                    ..
                })
            )
        });
        if let Some(active) = self.active.take() {
            debug_assert_eq!(active.key, SHORTCUT_KEY_V);
            if events.last().is_some_and(|event| matches!(event,
                protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Key { key, state: 1, .. })
                    if shortcut_modifier_key(*key).is_some_and(|(bit, _)| bit == active.target.modifiers)
            )) {
                events.pop();
            }
            self.consumed_modifiers |=
                active.pending_source | active.forwarded_source | active.consumed_source;
        }
    }

    fn paste_events(&self) -> Vec<protocol::InputEvent> {
        let native = native_shortcut_modifier();
        let modifier = shortcut_left_modifier_key(native);
        let held = self.forwarded_modifiers & shortcut_modifier_mask(native) != 0;
        let mut events = Vec::with_capacity(4);
        if !held {
            events.push(shortcut_key_input(0, modifier, 1));
        }
        events.push(shortcut_key_input(0, SHORTCUT_KEY_V, 1));
        events.push(shortcut_key_input(0, SHORTCUT_KEY_V, 0));
        if !held {
            events.push(shortcut_key_input(0, modifier, 0));
        }
        events
    }

    fn translate(
        &mut self,
        event: protocol::InputEvent,
        shortcuts: ClipboardShortcuts,
        native: ShortcutModifier,
    ) -> Vec<protocol::InputEvent> {
        match event {
            protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Key { time, key, state }) => {
                self.translate_key(time, key, state, shortcuts, native)
            }
            protocol::InputEvent::Keyboard(event @ protocol::KeyboardEvent::Modifiers { .. }) => {
                self.translate_modifiers(event)
            }
            protocol::InputEvent::Pointer(protocol::PointerEvent::Motion { .. }) => vec![event],
            protocol::InputEvent::Pointer(pointer) => {
                let mut events = self.finish(0);
                events.extend(self.flush_suppressed(0));
                events.push(protocol::InputEvent::Pointer(pointer));
                events
            }
        }
    }

    fn translate_modifiers(&mut self, event: protocol::KeyboardEvent) -> Vec<protocol::InputEvent> {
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
                    depressed: (depressed & !shortcut_xkb_mask(active.source))
                        | active.target.xkb_mask(),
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
            return self.translate_modifier_key(time, key, state, bit, modifier, shortcuts, native);
        }

        if key == SHORTCUT_KEY_V && self.deferred_paste_key {
            self.deferred_paste_key = state != 0;
            return Vec::new();
        }
        if self.released_early.remove(&key) && state == 0 {
            return Vec::new();
        }
        if let Some(active) = self.active.filter(|active| active.key == key) {
            if state == 0 {
                let released = self.finish(time);
                self.released_early.remove(&key);
                return released;
            }
            return vec![shortcut_key_input(time, active.target.key, state)];
        }

        let mut events = self.finish(time);
        if state != 0 {
            if self.swapped_mac_control
                && key == input_event::scancode::Linux::KeyBackspace as u32
                && self.matches(ShortcutModifier::Meta)
            {
                let target = ShortcutTarget::new(key, SHORTCUT_LEFT_ALT);
                events.extend(self.start(time, key, ShortcutModifier::Meta, target));
                return events;
            }
            if let Some(target) = self.text_target(key) {
                events.extend(self.start(time, key, ShortcutModifier::Control, target));
                return events;
            }
            let shortcut = match key {
                SHORTCUT_KEY_C => Some((shortcuts.copy, ClipboardShortcutAction::Copy)),
                SHORTCUT_KEY_V => Some((shortcuts.paste, ClipboardShortcutAction::Paste)),
                _ => None,
            };
            if let Some((source, action)) = shortcut
                && self.matches(source)
            {
                if state == 1 {
                    self.action = Some(action);
                }
                if source != native {
                    let target = ShortcutTarget::new(key, shortcut_left_modifier_key(native));
                    events.extend(self.start(time, key, source, target));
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
            self.finish(time)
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
                if self.pressed_modifiers & shortcut_modifier_mask(active.source) == 0 {
                    events.extend(self.finish(time));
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

        if is_shortcut_candidate(modifier, shortcuts, native)
            || self.windows_text_shortcuts && modifier == Some(ShortcutModifier::Control)
        {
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
        target: ShortcutTarget,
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
        events.extend(shortcut_modifier_events(time, target.modifiers, 1));
        events.push(shortcut_key_input(time, target.key, 1));
        self.active = Some(ActiveShortcut {
            key,
            target,
            source,
            pending_source,
            consumed_source,
            forwarded_source,
        });
        events
    }

    fn finish(&mut self, time: u32) -> Vec<protocol::InputEvent> {
        let Some(active) = self.active.take() else {
            return Vec::new();
        };
        self.released_early.insert(active.key);
        let mut events = vec![shortcut_key_input(time, active.target.key, 0)];
        events.extend(shortcut_modifier_events(time, active.target.modifiers, 0));
        let held = self.pressed_modifiers & shortcut_modifier_mask(active.source);
        let restore = active.forwarded_source & held;
        self.forwarded_modifiers |= restore;
        self.consumed_modifiers |= (active.pending_source | active.consumed_source) & held;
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
        if let Some(active) = self.active.take() {
            events.push(shortcut_key_input(0, active.target.key, 0));
            events.extend(shortcut_modifier_events(0, active.target.modifiers, 0));
        }
        events.extend(shortcut_modifier_events(0, self.forwarded_modifiers, 0));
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
    include!("shortcuts_tests.rs");
}

#[cfg(test)]
mod text_shortcut_tests {
    include!("text_shortcut_tests.rs");
}
