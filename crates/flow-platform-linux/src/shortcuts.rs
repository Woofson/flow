//! Lets a window have the shortcuts that the desktop would keep, such as Super and Alt+Tab.

use std::{any::Any, sync::Arc};

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::{Backend, ObjectId},
    delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1,
};

use crate::{capture::Error, wayland::wayland};

struct State;

pub struct Shortcuts {
    connection: Connection,
    queue: EventQueue<State>,
    manager: ZwpKeyboardShortcutsInhibitManagerV1,
    seat: WlSeat,
    surface: WlSurface,
    held: Option<ZwpKeyboardShortcutsInhibitorV1>,
    /// Goes last, because everything above uses its connection.
    _window: Arc<dyn Any>,
}

impl Shortcuts {
    /// Fails on desktops that do not offer this.
    pub fn new<W: HasWindowHandle + HasDisplayHandle + 'static>(
        window: &Arc<W>,
    ) -> Result<Self, Error> {
        let display = window.display_handle().map_err(wayland)?.as_raw();
        let handle = window.window_handle().map_err(wayland)?.as_raw();
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) =
            (display, handle)
        else {
            return Err(Error::Wayland("not a Wayland window".into()));
        };
        // SAFETY: the pointer comes from a living window, which is kept below for as long as this lives.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        let (globals, queue) = registry_queue_init::<State>(&connection).map_err(wayland)?;
        let own = queue.handle();
        let manager = globals.bind(&own, 1..=1, ()).map_err(wayland)?;
        let seat = globals.bind(&own, 1..=1, ()).map_err(wayland)?;
        // SAFETY: as above, and a Wayland window handle always is a `wl_surface`.
        let id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) };
        let surface = WlSurface::from_id(&connection, id.map_err(wayland)?).map_err(wayland)?;
        Ok(Self {
            connection,
            queue,
            manager,
            seat,
            surface,
            held: None,
            _window: window.clone(),
        })
    }

    /// From now on, the window gets all shortcuts, or the desktop does.
    pub fn take(&mut self, all: bool) {
        match (all, self.held.take()) {
            (true, None) => {
                let own = self.queue.handle();
                let inhibitor = self
                    .manager
                    .inhibit_shortcuts(&self.surface, &self.seat, &own, ());
                self.held = Some(inhibitor);
            }
            (true, held) => self.held = held,
            (false, Some(held)) => held.destroy(),
            (false, None) => {}
        }
        let _ = self.queue.dispatch_pending(&mut State);
        let _ = self.connection.flush();
    }
}

impl Drop for Shortcuts {
    fn drop(&mut self) {
        self.take(false);
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ZwpKeyboardShortcutsInhibitManagerV1);
delegate_noop!(State: ignore ZwpKeyboardShortcutsInhibitorV1);
