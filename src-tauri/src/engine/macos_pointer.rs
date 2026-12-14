use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use core_foundation::{
    base::TCFType,
    string::{CFString, CFStringRef},
};
use core_graphics::{
    display::CGDisplay,
    event::{CGEvent, CGEventTapLocation, CGEventType, CGMouseButton, EventField},
    event_source::{CGEventSource, CGEventSourceStateID},
    geometry::CGPoint,
};
use foreign_types::ForeignType;
use input_event::{BTN_BACK, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Event, PointerEvent};

use super::{
    motion_prediction::{Prediction, Step},
    pointer_motion::{Bounds, Point, PointerMotion, click_count, tap_deltas},
};
use crate::model::Edge;

pub(super) struct MacPointer {
    source: CGEventSource,
    linear: bool,
    motion: PointerMotion,
    prediction: Prediction,
    predict: bool,
    has_idle_signal: bool,
    displays: Vec<Bounds>,
    buttons: BTreeMap<u32, i64>,
    event_number: i64,
    previous_click: Option<(u32, Instant, i64, Point)>,
    last_event: Instant,
    last_post: Option<(u32, Instant)>,
    last_displays: Instant,
    activity_id: Option<u32>,
}

impl MacPointer {
    pub(super) fn new(linear: bool, predict: bool, wake_display: bool) -> Result<Self, String> {
        let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
            .map_err(|_| "could not create the mouse event source".to_owned())?;
        unsafe {
            CGEventSourceSetLocalEventsSuppressionInterval(source.as_ptr(), 0.0);
            for state in [0, 1] {
                CGEventSourceSetLocalEventsFilterDuringSuppressionState(source.as_ptr(), 7, state);
            }
        }
        Ok(Self {
            source,
            linear,
            motion: PointerMotion::default(),
            prediction: Prediction::default(),
            predict,
            has_idle_signal: false,
            displays: display_bounds(),
            buttons: BTreeMap::new(),
            event_number: 1,
            previous_click: None,
            last_event: Instant::now(),
            last_post: None,
            last_displays: Instant::now(),
            activity_id: wake_display.then_some(0),
        })
    }

    pub(super) fn enter(&mut self, edge: Edge) {
        self.finish_prediction();
        self.has_idle_signal = false;
        self.declare_activity();
        self.last_event = Instant::now();
        self.last_post = None;
        self.motion.enter(edge);
        self.refresh_displays();
        self.previous_click = None;
    }

    pub(super) fn returning(&self) -> bool {
        self.motion.returning()
    }

    pub(super) fn can_pace(&self) -> bool {
        self.linear && self.buttons.is_empty() && !self.returning()
    }

    fn declare_activity(&mut self) {
        let Some(id) = self.activity_id.as_mut() else {
            return;
        };
        let reason = CFString::new("Mac Mirror input handoff");
        let result = unsafe {
            IOPMAssertionDeclareUserActivity(reason.as_concrete_TypeRef(), USER_ACTIVE_LOCAL, id)
        };
        if result != 0 {
            *id = 0;
        }
        crate::diagnostics::event("input.display_wake", serde_json::json!({"result": result}));
    }

    fn refresh_displays(&mut self) {
        let _span = super::Span::new(super::Timing::DisplayRefresh);
        let updated = display_bounds();
        if !updated.is_empty() && updated != self.displays {
            self.prediction = Prediction::default();
        }
        self.motion.refresh_displays(&mut self.displays, updated);
        self.last_displays = Instant::now();
    }

    pub(super) fn release(&mut self) {
        self.finish_prediction();
        self.has_idle_signal = false;
        for button in self.buttons.keys().copied().collect::<Vec<_>>() {
            let _ = self.consume(
                Event::Pointer(PointerEvent::Button {
                    time: 0,
                    button,
                    state: 0,
                }),
                &[],
                Instant::now(),
            );
        }
        self.motion = PointerMotion::default();
        self.last_post = None;
        self.previous_click = None;
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.prediction.deadline()
    }

    pub(super) fn tick(&mut self) -> Result<(), String> {
        if !self.can_pace() {
            self.finish_prediction();
            return Ok(());
        }
        if self.last_displays.elapsed() >= Duration::from_millis(250) {
            self.refresh_displays();
        }
        let correcting = self.prediction.correcting();
        if let Some(step) = self.prediction.tick(Instant::now(), &self.displays) {
            self.post_step(step, correcting, None)?;
        }
        Ok(())
    }

    pub(super) fn finish_prediction(&mut self) {
        if let Some(step) = self.prediction.finish()
            && let Err(error) = self.post_step(step, true, None)
        {
            crate::diagnostics::count(super::Counter::EmulationErrors);
            log::error!("could not restore the confirmed mouse position: {error}");
        }
    }

    fn post_step(
        &mut self,
        step: Step,
        correcting: bool,
        source_time: Option<u32>,
    ) -> Result<(), String> {
        if step.dx == 0.0 && step.dy == 0.0 {
            if let (Some(time), Some((previous, _))) = (source_time, &mut self.last_post) {
                *previous = time;
            }
            return Ok(());
        }
        let observed = CGEvent::new(self.source.clone())
            .map_err(|_| "could not read the current mouse state".to_owned())?;
        let (dx, dy) = tap_deltas(step.point, step.dx, step.dy, &self.displays);
        let event = CGEvent::new_mouse_event(
            self.source.clone(),
            CGEventType::MouseMoved,
            CGPoint::new(step.point.x, step.point.y),
            CGMouseButton::Left,
        )
        .map_err(|_| "could not create a predicted mouse event".to_owned())?;
        event.set_flags(observed.get_flags());
        event.set_double_value_field(EventField::MOUSE_EVENT_DELTA_X, dx);
        event.set_double_value_field(EventField::MOUSE_EVENT_DELTA_Y, dy);
        {
            let _span = super::Span::new(super::Timing::PointerPost);
            event.post(CGEventTapLocation::Session);
        }
        crate::diagnostics::count(if correcting {
            super::Counter::MotionCorrected
        } else {
            super::Counter::MotionPredicted
        });
        if let Some(time) = source_time.or_else(|| self.last_post.map(|(time, _)| time)) {
            self.record_post(time);
        }
        Ok(())
    }

    pub(super) fn consume(
        &mut self,
        event: Event,
        path: &[(f64, f64)],
        arrival: Instant,
    ) -> Result<bool, String> {
        match event {
            Event::Pointer(PointerEvent::Motion {
                time: 0,
                dx: 0.0,
                dy: 0.0,
            }) => {
                self.has_idle_signal = true;
                self.prediction.idle(Instant::now());
                return Ok(true);
            }
            Event::Pointer(PointerEvent::Motion { time, .. }) if time != 0 && self.can_pace() => {}
            _ => self.finish_prediction(),
        }
        let Event::Pointer(pointer @ (PointerEvent::Motion { .. } | PointerEvent::Button { .. })) =
            event
        else {
            return Ok(false);
        };
        if self.last_event.elapsed() > Duration::from_millis(250) {
            self.prediction = Prediction::default();
            if self.buttons.is_empty() {
                self.motion.reset();
            }
            if CGDisplay::main().is_asleep() {
                self.declare_activity();
            }
        }
        self.last_event = Instant::now();
        if self.last_displays.elapsed() >= Duration::from_millis(250) {
            self.refresh_displays();
        }
        if self.displays.is_empty() {
            return Err("no active display for pointer input".to_owned());
        }
        let observed = {
            let _span = super::Span::new(super::Timing::PointerSample);
            CGEvent::new(self.source.clone())
                .map_err(|_| "could not read the current mouse state".to_owned())?
        };
        let location = observed.location();
        let sampled = Point {
            x: location.x,
            y: location.y,
        };
        let (point, kind, button, number, clicks, dx, dy) = match pointer {
            PointerEvent::Motion { time, dx, dy } => {
                let point = if path.len() > 1 {
                    self.motion.advance_path(sampled, path, &self.displays)
                } else {
                    self.motion
                        .advance(sampled, dx, dy, self.linear, &self.displays)
                };
                let Some(point) = point else {
                    self.finish_prediction();
                    return Ok(true);
                };
                if self.can_pace()
                    && self.predict
                    && self.has_idle_signal
                    && time != 0
                    && let Some(step) = self.prediction.receive(
                        point,
                        time,
                        arrival,
                        Instant::now(),
                        &self.displays,
                    )
                {
                    self.post_step(step, true, Some(time))?;
                    return Ok(true);
                }
                let (dx, dy) = if self.can_pace() {
                    tap_deltas(point, dx, dy, &self.displays)
                } else {
                    (dx, dy)
                };
                let held = self.buttons.first_key_value();
                let button = held.map_or(BTN_LEFT, |(&button, _)| button);
                let kind = match held.map(|(&button, _)| button) {
                    Some(BTN_LEFT) => CGEventType::LeftMouseDragged,
                    Some(BTN_RIGHT) => CGEventType::RightMouseDragged,
                    Some(_) => CGEventType::OtherMouseDragged,
                    None => CGEventType::MouseMoved,
                };
                (
                    point,
                    kind,
                    button,
                    held.map_or(0, |(_, &number)| number),
                    0,
                    dx,
                    dy,
                )
            }
            PointerEvent::Button { button, state, .. } => {
                if !matches!(
                    button,
                    BTN_LEFT | BTN_RIGHT | BTN_MIDDLE | BTN_BACK | BTN_FORWARD
                ) {
                    return Ok(false);
                }
                let down = state != 0;
                let kind = match (button, down) {
                    (BTN_LEFT, true) => CGEventType::LeftMouseDown,
                    (BTN_LEFT, false) => CGEventType::LeftMouseUp,
                    (BTN_RIGHT, true) => CGEventType::RightMouseDown,
                    (BTN_RIGHT, false) => CGEventType::RightMouseUp,
                    (_, true) => CGEventType::OtherMouseDown,
                    (_, false) => CGEventType::OtherMouseUp,
                };
                let number = if down {
                    self.event_number = self.event_number.wrapping_add(1).max(1);
                    self.buttons.insert(button, self.event_number);
                    self.event_number
                } else {
                    self.buttons.remove(&button).unwrap_or(self.event_number)
                };
                let point = if self.linear {
                    self.motion.position(sampled)
                } else {
                    sampled
                };
                let clicks = if down {
                    let now = Instant::now();
                    let clicks = click_count(self.previous_click, button, point, now);
                    self.previous_click = Some((button, now, clicks, point));
                    clicks
                } else {
                    self.previous_click.map_or(1, |(_, _, clicks, _)| clicks)
                };
                (point, kind, button, number, clicks, 0.0, 0.0)
            }
            _ => unreachable!(),
        };
        let mouse_button = match button {
            BTN_LEFT => CGMouseButton::Left,
            BTN_RIGHT => CGMouseButton::Right,
            _ => CGMouseButton::Center,
        };
        let event = CGEvent::new_mouse_event(
            self.source.clone(),
            kind,
            CGPoint::new(point.x, point.y),
            mouse_button,
        )
        .map_err(|_| "could not create a mouse event".to_owned())?;
        event.set_flags(observed.get_flags());
        event.set_integer_value_field(EventField::MOUSE_EVENT_NUMBER, number);
        event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, clicks);
        event.set_integer_value_field(
            EventField::MOUSE_EVENT_BUTTON_NUMBER,
            match button {
                BTN_LEFT => 0,
                BTN_RIGHT => 1,
                BTN_BACK => 3,
                BTN_FORWARD => 4,
                _ => 2,
            },
        );
        event.set_double_value_field(EventField::MOUSE_EVENT_DELTA_X, dx);
        event.set_double_value_field(EventField::MOUSE_EVENT_DELTA_Y, dy);
        event.set_double_value_field(
            EventField::MOUSE_EVENT_PRESSURE,
            if self.buttons.is_empty() { 0.0 } else { 1.0 },
        );
        {
            let _span = super::Span::new(super::Timing::PointerPost);
            event.post(if self.linear {
                CGEventTapLocation::Session
            } else {
                CGEventTapLocation::HID
            });
        }
        if let PointerEvent::Motion { time, .. } = pointer {
            self.record_post(time);
        } else {
            self.last_post = None;
        }
        Ok(true)
    }

    fn record_post(&mut self, time: u32) {
        let now = Instant::now();
        crate::diagnostics::count(super::Counter::MotionPosts);
        if let Some((previous, at)) = self.last_post.replace((time, now))
            && super::motion_timing::source_interval(previous, time).is_some()
            && now.duration_since(at) < Duration::from_millis(250)
        {
            crate::diagnostics::elapsed(super::Timing::MotionPostGap, now.duration_since(at));
        }
    }
}

pub(super) fn display_bounds() -> Vec<Bounds> {
    let mut displays = CGDisplay::active_displays().unwrap_or_default();
    if displays.is_empty() {
        let main = CGDisplay::main();
        if main.is_online() && main.is_asleep() {
            displays.push(main.id);
        }
    }
    let mut bounds = displays
        .into_iter()
        .map(|id| {
            let bounds = CGDisplay::new(id).bounds();
            Bounds {
                origin: Point {
                    x: bounds.origin.x,
                    y: bounds.origin.y,
                },
                width: bounds.size.width,
                height: bounds.size.height,
            }
        })
        .filter(|bounds| bounds.width >= 1.0 && bounds.height >= 1.0)
        .collect::<Vec<_>>();
    bounds.sort_by(|a, b| {
        a.origin
            .x
            .total_cmp(&b.origin.x)
            .then_with(|| a.origin.y.total_cmp(&b.origin.y))
            .then_with(|| a.width.total_cmp(&b.width))
            .then_with(|| a.height.total_cmp(&b.height))
    });
    bounds
}

const USER_ACTIVE_LOCAL: u32 = 0;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionDeclareUserActivity(name: CFStringRef, kind: u32, id: *mut u32) -> i32;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceSetLocalEventsSuppressionInterval(
        source: *mut core_graphics::sys::CGEventSource,
        seconds: f64,
    );
    fn CGEventSourceSetLocalEventsFilterDuringSuppressionState(
        source: *mut core_graphics::sys::CGEventSource,
        filter: u32,
        state: u32,
    );
}
