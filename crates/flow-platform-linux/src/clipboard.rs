//! Copies text. On Wayland, the program that has copied something hands it out itself to
//! everybody who pastes, so it has to stay until somebody copies something else.

use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::OwnedFd,
    process::{Command, Stdio},
    thread,
};

use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop, event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
    },
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::ExtDataControlOfferV1,
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

use crate::{capture::Error, wayland::wayland};

/// What programs call plain text.
const KINDS: [&str; 5] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
    "TEXT",
];
/// A pipe takes this much at once, so that nobody who does not read can hold us up.
pub const MOST: usize = 60_000;

struct State {
    text: String,
    /// Somebody else has copied something.
    over: bool,
}

/// Copies this text. This program is started once more to hand it out, so that the text stays when
/// this one ends. The program needs a command `hand-out` for that, see [`hand_out_input`].
pub fn copy(text: &str) -> io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    crate::tray::keep_apart(&mut command);
    command.arg("hand-out").stdin(Stdio::piped());
    let mut program = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut to) = program.stdin.take() {
        to.write_all(text.as_bytes())?;
    }
    // It says something as soon as the text can be pasted, and nothing if it fails.
    let mut said = [0];
    let from = program.stdout.take();
    let copied = from.is_some_and(|mut from| from.read_exact(&mut said).is_ok());
    // It ends when something else is copied.
    thread::spawn(move || program.wait());
    copied
        .then_some(())
        .ok_or_else(|| io::Error::other("this desktop does not let us copy"))
}

/// Hands out what comes from the standard input, and says so on the standard output once it can
/// be pasted.
pub fn hand_out_input() -> Result<(), Error> {
    let mut text = String::new();
    let input = io::stdin().take(MOST as u64 + 1);
    let read = { input }.read_to_string(&mut text);
    read.map_err(|e| Error::Wayland(format!("no text to copy: {e}")))?;
    hand_out(text, || {
        let mut out = io::stdout();
        let _ = out.write_all(b"\n").and_then(|()| out.flush());
    })
}

/// Copies this text and calls `ready`. Then it hands the text out, and returns when something
/// else was copied. Fails on desktops that let only the program in front copy.
fn hand_out(text: String, ready: impl FnOnce()) -> Result<(), Error> {
    if text.len() > MOST {
        return Err(Error::Wayland("too much text to copy".into()));
    }
    let connection = Connection::connect_to_env().map_err(wayland)?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection).map_err(wayland)?;
    let own = queue.handle();
    let seat: WlSeat = globals.bind(&own, 1..=1, ()).map_err(wayland)?;
    if let Ok(manager) = globals.bind::<ExtDataControlManagerV1, _, _>(&own, 1..=1, ()) {
        let source = manager.create_data_source(&own, ());
        KINDS.iter().for_each(|kind| source.offer((*kind).into()));
        let device = manager.get_data_device(&seat, &own, ());
        device.set_selection(Some(&source));
    } else {
        let manager: ZwlrDataControlManagerV1 = globals
            .bind(&own, 1..=1, ())
            .map_err(|_| Error::Wayland("this desktop does not let us copy".into()))?;
        let source = manager.create_data_source(&own, ());
        KINDS.iter().for_each(|kind| source.offer((*kind).into()));
        let device = manager.get_data_device(&seat, &own, ());
        device.set_selection(Some(&source));
    }
    let mut state = State { text, over: false };
    queue.roundtrip(&mut state).map_err(wayland)?;
    ready();
    while !state.over {
        queue.blocking_dispatch(&mut state).map_err(wayland)?;
    }
    Ok(())
}

impl State {
    fn give(&self, to: OwnedFd) {
        // Whoever wanted it may be gone.
        let _ = File::from(to).write_all(self.text.as_bytes());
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

/// Both protocols are the same, except for their names.
macro_rules! protocol {
    ($source:ident, $sources:ident, $device:ident, $devices:ident, $offer:ident) => {
        impl Dispatch<$source, ()> for State {
            fn event(
                state: &mut Self,
                _: &$source,
                event: $sources::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    $sources::Event::Send { fd, .. } => state.give(fd),
                    $sources::Event::Cancelled => state.over = true,
                    _ => {}
                }
            }
        }

        impl Dispatch<$device, ()> for State {
            fn event(
                state: &mut Self,
                _: &$device,
                event: $devices::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    // What others have copied is not for us.
                    $devices::Event::DataOffer { id } => id.destroy(),
                    $devices::Event::Finished => state.over = true,
                    _ => {}
                }
            }

            event_created_child!(State, $device, [
                $devices::EVT_DATA_OFFER_OPCODE => ($offer, ()),
            ]);
        }

        delegate_noop!(State: ignore $offer);
    };
}

protocol!(
    ExtDataControlSourceV1,
    ext_data_control_source_v1,
    ExtDataControlDeviceV1,
    ext_data_control_device_v1,
    ExtDataControlOfferV1
);
protocol!(
    ZwlrDataControlSourceV1,
    zwlr_data_control_source_v1,
    ZwlrDataControlDeviceV1,
    zwlr_data_control_device_v1,
    ZwlrDataControlOfferV1
);
delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ExtDataControlManagerV1);
delegate_noop!(State: ZwlrDataControlManagerV1);
