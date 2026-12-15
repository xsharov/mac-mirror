use super::{
    super::{mac_keyboard::MacKeyboard, macos_pointer::MacPointer, normalize_emulated_input},
    channel::pairing_key,
    receiver::{self, Target},
};
use crate::{
    model::Edge,
    protocol::{InputEvent, PointerEvent},
    startup::macos::{DIRECTORY, mm_console_has_user},
};
use core_graphics::{
    event::{CGEvent, CGEventTapLocation, ScrollEventUnit},
    event_source::{CGEventSource, CGEventSourceStateID},
};
use input_event::{BTN_BACK, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT};
use std::{
    fs, io,
    net::Ipv4Addr,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, runtime::Builder, task::LocalSet};

static EXIT: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    EXIT.store(true, Ordering::Relaxed);
}

fn finished() -> bool {
    EXIT.load(Ordering::Relaxed)
        || unsafe { mm_console_has_user() }
        || fs::metadata("/dev/console").is_ok_and(|info| info.uid() != 0)
}

pub(crate) fn run() -> io::Result<()> {
    if unsafe { libc::geteuid() != 0 || libc::getppid() != 1 } || finished() {
        return Ok(());
    }
    let base = Path::new(DIRECTORY);
    let path = base.join("pairing.key");
    let info = fs::symlink_metadata(&path)?;
    if !info.is_file() || info.uid() != 0 || info.mode() & 0o077 != 0 {
        return Err(io::Error::other("Unsafe login pairing file"));
    }
    let key = pairing_key(fs::read_to_string(path)?.trim()).map_err(io::Error::other)?;
    let port: u16 = fs::read_to_string(base.join("port"))?
        .trim()
        .parse()
        .map_err(io::Error::other)?;
    if port == 0 {
        return Err(io::Error::other("Invalid login port"));
    }
    unsafe {
        libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
    }
    let runtime = Builder::new_current_thread().enable_all().build()?;
    LocalSet::new().block_on(&runtime, async move {
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await?;
        let serve = receiver::serve(listener, key, LoginInput::new);
        tokio::pin!(serve);
        let mut check = tokio::time::interval(Duration::from_millis(250));
        loop {
            tokio::select! {
                biased;
                _ = check.tick() => {
                    if finished() || !base.join("pairing.key").is_file() {
                        return Ok(());
                    }
                }
                result = &mut serve => return result,
            }
        }
    })
}

struct LoginInput {
    pointer: MacPointer,
    keyboard: MacKeyboard,
}

impl LoginInput {
    fn new() -> Option<Self> {
        if finished() || !crate::permissions::state().input_control {
            return None;
        }
        Some(Self {
            pointer: MacPointer::new(true, false, true).ok()?,
            keyboard: MacKeyboard::default(),
        })
    }

    fn scroll(axis: u8, value: f64) -> Result<(), String> {
        let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
            .map_err(|_| "Cannot create scroll source")?;
        let amount = value.round().clamp(-1000., 1000.) as i32;
        let (x, y) = if axis == 0 { (0, amount) } else { (amount, 0) };
        let event = CGEvent::new_scroll_event(source, ScrollEventUnit::PIXEL, 2, y, x, 0)
            .map_err(|_| "Cannot create scroll event")?;
        event.post(CGEventTapLocation::Session);
        Ok(())
    }
}

impl Target for LoginInput {
    fn enter(&mut self, edge: Edge) {
        self.pointer.enter(edge);
    }

    fn input(&mut self, event: InputEvent) -> Result<bool, String> {
        match normalize_emulated_input(event) {
            InputEvent::Keyboard(key) => self.keyboard.consume(key.into())?,
            InputEvent::Pointer(PointerEvent::Axis { axis, value, .. }) => {
                Self::scroll(axis, value)?
            }
            InputEvent::Pointer(PointerEvent::AxisDiscrete120 { axis, value }) => {
                Self::scroll(axis, f64::from(value) / 3.)?
            }
            InputEvent::Pointer(PointerEvent::Button { button, state, .. })
                if !matches!(
                    button,
                    BTN_LEFT | BTN_RIGHT | BTN_MIDDLE | BTN_BACK | BTN_FORWARD
                ) || state > 1 =>
            {
                return Ok(false);
            }
            event => {
                self.pointer.consume(event.into(), &[], Instant::now())?;
            }
        }
        Ok(self.pointer.returning())
    }

    fn release(&mut self) {
        self.keyboard.release_all();
        self.pointer.release();
    }
}
