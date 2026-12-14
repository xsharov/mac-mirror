#[cfg(target_os = "macos")]
#[derive(Default)]
struct LayoutSwitchState {
    pending: Vec<protocol::KeyboardEvent>,
    forwarded: u8,
    swallowed: u8,
    controls: u8,
}

#[cfg(not(target_os = "macos"))]
#[derive(Default)]
struct LayoutSwitchState;

#[cfg(target_os = "macos")]
const LEFT_SHIFT: u32 = input_event::scancode::Linux::KeyLeftShift as u32;
#[cfg(target_os = "macos")]
const RIGHT_SHIFT: u32 = input_event::scancode::Linux::KeyRightShift as u32;
#[cfg(target_os = "macos")]
const LEFT_ALT: u32 = input_event::scancode::Linux::KeyLeftAlt as u32;
#[cfg(target_os = "macos")]
const RIGHT_ALT: u32 = input_event::scancode::Linux::KeyRightalt as u32;
#[cfg(target_os = "macos")]
const LEFT_CONTROL: u32 = input_event::scancode::Linux::KeyLeftCtrl as u32;
#[cfg(target_os = "macos")]
const RIGHT_CONTROL: u32 = input_event::scancode::Linux::KeyRightCtrl as u32;
#[cfg(target_os = "macos")]
const SPACE: u32 = input_event::scancode::Linux::KeySpace as u32;
#[cfg(target_os = "macos")]
const SHIFT_MASK: u8 = 0b0011;
#[cfg(target_os = "macos")]
const ALT_MASK: u8 = 0b1100;
#[cfg(target_os = "macos")]
const XKB_SHIFT_MASK: u32 = 1 << 0;
#[cfg(target_os = "macos")]
const XKB_ALT_MASK: u32 = 1 << 3;

#[cfg(target_os = "macos")]
fn translate_layout_input(
    state: &mut LayoutSwitchState,
    event: protocol::InputEvent,
    settings: &AppSettings,
) -> Vec<protocol::InputEvent> {
    if !settings.windows_layout_switch {
        let mut events = state.flush_pending();
        events.push(event);
        return events;
    }
    match event {
        protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Key {
            time,
            key,
            state: key_state,
        }) => {
            if let Some(bit) = candidate_bit(key) {
                if key_state == 0 {
                    state.release_candidate(time, key, bit)
                } else {
                    state.press_candidate(time, key, key_state, bit)
                }
            } else {
                let mut events = state.flush_pending();
                if let Some(bit) = control_bit(key, settings.swap_command_control) {
                    if key_state == 0 {
                        state.controls &= !bit;
                    } else {
                        state.controls |= bit;
                    }
                }
                events.push(event);
                events
            }
        }
        protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Modifiers {
            mut depressed,
            mut latched,
            mut locked,
            group,
        }) => {
            let mut events = state.flush_pending();
            let suppressed = state.swallowed_xkb_mask();
            depressed &= !suppressed;
            latched &= !suppressed;
            locked &= !suppressed;
            events.push(protocol::InputEvent::Keyboard(
                protocol::KeyboardEvent::Modifiers {
                    depressed,
                    latched,
                    locked,
                    group,
                },
            ));
            events
        }
        _ => {
            let mut events = state.flush_pending();
            events.push(event);
            events
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn translate_layout_input(
    _state: &mut LayoutSwitchState,
    event: protocol::InputEvent,
    _settings: &AppSettings,
) -> Vec<protocol::InputEvent> {
    vec![event]
}

#[cfg(target_os = "macos")]
impl LayoutSwitchState {
    fn press_candidate(
        &mut self,
        time: u32,
        key: u32,
        key_state: u8,
        bit: u8,
    ) -> Vec<protocol::InputEvent> {
        if self.swallowed != 0 {
            self.swallowed |= bit;
            return Vec::new();
        }
        let pending = self.pending_mask();
        if pending & bit != 0 || self.forwarded & bit != 0 {
            return Vec::new();
        }
        if self.controls != 0 {
            let mut events = self.flush_pending();
            self.forwarded |= bit;
            events.push(key_input(time, key, key_state));
            return events;
        }
        let held = pending | self.forwarded;
        let complement = if bit & SHIFT_MASK != 0 {
            ALT_MASK
        } else {
            SHIFT_MASK
        };
        if held & complement == 0 {
            self.pending.push(protocol::KeyboardEvent::Key {
                time,
                key,
                state: key_state,
            });
            return Vec::new();
        }
        let mut events = Vec::with_capacity(8);
        for (held_key, held_bit) in candidate_keys() {
            if self.forwarded & held_bit != 0 {
                events.push(key_input(time, held_key, 0));
            }
        }
        self.swallowed |= held | bit;
        self.forwarded = 0;
        self.pending.clear();
        events.extend(layout_shortcut(time));
        events
    }

    fn release_candidate(&mut self, time: u32, key: u32, bit: u8) -> Vec<protocol::InputEvent> {
        if self.swallowed & bit != 0 {
            self.swallowed &= !bit;
            if self.swallowed & SHIFT_MASK != 0 && self.swallowed & ALT_MASK != 0 {
                return Vec::new();
            }
            let remaining = std::mem::take(&mut self.swallowed);
            let mut events = Vec::with_capacity(4);
            for (held_key, held_bit) in candidate_keys() {
                if remaining & held_bit != 0 {
                    self.forwarded |= held_bit;
                    events.push(key_input(time, held_key, 1));
                }
            }
            return events;
        }
        let mut events = if self.pending_mask() & bit != 0 {
            self.flush_pending()
        } else {
            Vec::new()
        };
        self.forwarded &= !bit;
        events.push(key_input(time, key, 0));
        events
    }

    fn flush_pending(&mut self) -> Vec<protocol::InputEvent> {
        let pending = std::mem::take(&mut self.pending);
        for event in &pending {
            if let protocol::KeyboardEvent::Key { key, .. } = event
                && let Some(bit) = candidate_bit(*key)
            {
                self.forwarded |= bit;
            }
        }
        pending
            .into_iter()
            .map(protocol::InputEvent::Keyboard)
            .collect()
    }

    fn pending_mask(&self) -> u8 {
        self.pending.iter().fold(0, |mask, event| match event {
            protocol::KeyboardEvent::Key { key, .. } => {
                mask | candidate_bit(*key).unwrap_or_default()
            }
            protocol::KeyboardEvent::Modifiers { .. } => mask,
        })
    }

    fn swallowed_xkb_mask(&self) -> u32 {
        let mut mask = 0;
        if self.swallowed & SHIFT_MASK != 0 {
            mask |= XKB_SHIFT_MASK;
        }
        if self.swallowed & ALT_MASK != 0 {
            mask |= XKB_ALT_MASK;
        }
        mask
    }
}

#[cfg(target_os = "macos")]
fn candidate_bit(key: u32) -> Option<u8> {
    match key {
        LEFT_SHIFT => Some(0b0001),
        RIGHT_SHIFT => Some(0b0010),
        LEFT_ALT => Some(0b0100),
        RIGHT_ALT => Some(0b1000),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn control_bit(key: u32, swapped: bool) -> Option<u8> {
    match key {
        LEFT_CONTROL => Some(0b01),
        RIGHT_CONTROL => Some(0b10),
        SHORTCUT_LEFT_META if swapped => Some(0b100),
        SHORTCUT_RIGHT_META if swapped => Some(0b1000),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn candidate_keys() -> [(u32, u8); 4] {
    [
        (LEFT_SHIFT, 0b0001),
        (RIGHT_SHIFT, 0b0010),
        (LEFT_ALT, 0b0100),
        (RIGHT_ALT, 0b1000),
    ]
}

#[cfg(target_os = "macos")]
fn key_input(time: u32, key: u32, state: u8) -> protocol::InputEvent {
    protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Key { time, key, state })
}

#[cfg(target_os = "macos")]
fn layout_shortcut(time: u32) -> [protocol::InputEvent; 4] {
    [
        key_input(time, LEFT_CONTROL, 1),
        key_input(time, SPACE, 1),
        key_input(time, SPACE, 0),
        key_input(time, LEFT_CONTROL, 0),
    ]
}
