use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use videox::Feedback;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::{Backend, ObjectId},
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry::WlRegistry, wl_surface::WlSurface},
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::{self, WpPresentation},
    wp_presentation_feedback::{self, WpPresentationFeedback},
};
use winit::{
    raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle},
    window::Window,
};

pub struct Presentation {
    queue: EventQueue<State>,
    state: State,
    surface: WlSurface,
    global: WpPresentation,
    _connection: Connection,
    _window: Arc<Window>,
}
#[derive(Default)]
struct State {
    valid: bool,
    samples: Vec<Feedback>,
    pub refresh: Option<Duration>,
}
impl Presentation {
    pub fn new(window: Arc<Window>) -> Option<Self> {
        let RawDisplayHandle::Wayland(d) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        let RawWindowHandle::Wayland(w) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: this is a guest connection to the display of the retained
        // winit window. Only our private event queue is dispatched here.
        let backend = unsafe { Backend::from_foreign_display(d.display.as_ptr().cast()) };
        let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), w.surface.as_ptr().cast()) }
            .ok()?;
        let conn = Connection::from_backend(backend);
        let surface = WlSurface::from_id(&conn, id).ok()?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).ok()?;
        let global = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
        let mut state = State::default();
        queue.roundtrip(&mut state).ok()?;
        state.valid.then_some(Self {
            queue,
            state,
            surface,
            global,
            _connection: conn,
            _window: window,
        })
    }
    pub fn arm(&self, id: u64) {
        self.global
            .feedback(&self.surface, &self.queue.handle(), id);
    }
    pub fn poll(&mut self) -> (Option<Duration>, Vec<Feedback>) {
        let _ = self.queue.dispatch_pending(&mut self.state);
        (self.state.refresh, std::mem::take(&mut self.state.samples))
    }
}
impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WpPresentation, ()> for State {
    fn event(
        s: &mut Self,
        _: &WpPresentation,
        e: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = e {
            s.valid = clk_id == libc::CLOCK_MONOTONIC as u32;
        }
    }
}
impl Dispatch<WpPresentationFeedback, u64> for State {
    fn event(
        s: &mut Self,
        _: &WpPresentationFeedback,
        e: wp_presentation_feedback::Event,
        id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation_feedback::Event::Presented {
            tv_sec_hi,
            tv_sec_lo,
            tv_nsec,
            refresh,
            ..
        } = e
        {
            let at = Duration::new(((tv_sec_hi as u64) << 32) | tv_sec_lo as u64, tv_nsec);
            let mut t = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            let now = Instant::now();
            if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) } != 0 {
                return;
            }
            let reference = Duration::new(t.tv_sec as u64, t.tv_nsec as u32);
            let presented = if at > reference {
                now.checked_add(at - reference)
            } else {
                now.checked_sub(reference - at)
            };
            if let Some(presented) = presented {
                s.samples.push(Feedback { id: *id, presented })
            }
            s.refresh = (refresh > 0).then(|| Duration::from_nanos(refresh.into()));
        }
    }
}
impl Drop for Presentation {
    fn drop(&mut self) {
        self.global.destroy();
    }
}
