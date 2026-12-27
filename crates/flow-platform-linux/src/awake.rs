//! Holds off everything that the desktop does when nobody touches the computer: locking,
//! sleeping and switching the screens off. Video players do the same.

use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_compositor::WlCompositor,
        wl_registry::{self, WlRegistry},
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};

use crate::{
    capture::Error,
    hyprland::Hyprland,
    wayland::{self, wayland},
};

/// Works until it is dropped. If the program is killed, Hyprland ends it too.
pub struct Awake {
    connection: Connection,
    inhibitor: ZwpIdleInhibitorV1,
    surface: WlSurface,
}

impl Awake {
    pub fn start(hyprland: &Hyprland) -> Result<Self, Error> {
        let connection = wayland::connect(hyprland)?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection).map_err(wayland)?;
        let handle = queue.handle();
        let compositor: WlCompositor = globals.bind(&handle, 1..=1, ()).map_err(wayland)?;
        let manager: ZwpIdleInhibitManagerV1 = globals.bind(&handle, 1..=1, ()).map_err(wayland)?;
        // It belongs to a part of the screen, which is meant to be visible. Hyprland also
        // takes one that is never shown.
        let surface = compositor.create_surface(&handle, ());
        let inhibitor = manager.create_inhibitor(&surface, &handle, ());
        // Hears of it if Hyprland refused.
        queue.roundtrip(&mut State).map_err(wayland)?;
        Ok(Self {
            connection,
            inhibitor,
            surface,
        })
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.inhibitor.destroy();
        self.surface.destroy();
        // If this fails, the connection is gone, and with it the inhibitor.
        let _ = self.connection.flush();
    }
}

struct State;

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

delegate_noop!(State: WlCompositor);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: ZwpIdleInhibitManagerV1);
delegate_noop!(State: ZwpIdleInhibitorV1);

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use wayland_client::protocol::wl_seat::WlSeat;
    use wayland_protocols::ext::idle_notify::v1::client::{
        ext_idle_notification_v1::{self, ExtIdleNotificationV1},
        ext_idle_notifier_v1::ExtIdleNotifierV1,
    };

    use super::*;
    use crate::wayland::Stop;

    /// What programs like hypridle hear.
    #[derive(Default)]
    struct Idle(bool);

    #[test]
    #[ignore = "needs a live Hyprland desktop that nobody touches for some seconds"]
    fn the_desktop_is_idle_only_without_it() {
        let hyprland = Hyprland::from_env().unwrap();
        let connection = wayland::connect(&hyprland).unwrap();
        let (globals, mut queue) = registry_queue_init::<Idle>(&connection).unwrap();
        let handle = queue.handle();
        let seat: WlSeat = globals.bind(&handle, 1..=1, ()).unwrap();
        let notifier: ExtIdleNotifierV1 = globals.bind(&handle, 1..=1, ()).unwrap();
        let _notification = notifier.get_idle_notification(1000, &seat, &handle, ());
        let (mut idle, stop) = (Idle::default(), Stop::new().unwrap());
        let mut becomes = |wanted: bool, seconds: u64| {
            let end = Some(Instant::now() + Duration::from_secs(seconds));
            let done = |s: &Idle| s.0 == wanted;
            wayland::wait(&connection, &mut queue, &mut idle, &stop, end, done).unwrap()
        };
        assert!(becomes(true, 10), "somebody is using the computer");
        for _ in 0..2 {
            let awake = Awake::start(&hyprland).unwrap();
            assert!(becomes(false, 1));
            assert!(!becomes(true, 3));
            drop(awake);
            assert!(becomes(true, 10));
        }
    }

    impl Dispatch<ExtIdleNotificationV1, ()> for Idle {
        fn event(
            state: &mut Self,
            _: &ExtIdleNotificationV1,
            event: ext_idle_notification_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                ext_idle_notification_v1::Event::Idled => state.0 = true,
                ext_idle_notification_v1::Event::Resumed => state.0 = false,
                _ => {}
            }
        }
    }

    impl Dispatch<WlRegistry, GlobalListContents> for Idle {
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

    delegate_noop!(Idle: ignore WlSeat);
    delegate_noop!(Idle: ExtIdleNotifierV1);
}
