//! Copied text: hears what others copy, and copies something itself. On Wayland, the program that
//! has copied something hands it out itself to everybody who pastes, so it has to stay until
//! somebody copies something else.
//!
//! This works without a window, and Hyprland allows it even while the desktop is locked. Whoever
//! uses this has to say when it may not be used.

use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use flow_proto::clipboard::{Copied, MAX_COPY, Text};
use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec, eventfd, poll};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle,
    backend::WaylandError,
    delegate_noop, event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
    },
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

use crate::{
    capture::Error,
    hyprland::Hyprland,
    wayland::{self, wayland},
};

/// What programs call plain text, the best one first.
const KINDS: [&str; 5] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
    "TEXT",
];
/// Password managers add this to what should not be kept or sent anywhere.
const SECRET: &str = "x-kde-passwordManagerHint";
/// A program that offers more kinds than this is broken.
const MAX_KINDS: usize = 256;
/// As much as a pipe always takes at once if it takes anything, so that nobody who reads slowly
/// can hold us up.
const PIECE: usize = 4096;
/// Programs that paste at the same time.
const MAX_GIVING: usize = 64;
/// A program has this long to hand out what it has copied.
const PATIENCE: Duration = Duration::from_secs(5);
/// How often to look whether the clipboard may be used again.
const LOOK: Duration = Duration::from_millis(250);
/// The desktop has this long at the end to take over our text.
const FAREWELL: Duration = Duration::from_secs(1);

/// What to do with the clipboard of this desktop.
pub struct Rules {
    /// Also tell what was copied before this began.
    pub before: bool,
    /// Whether it may be used now. Asked before anything is read or copied. What others copy while
    /// it may not is never read, and what we should copy waits.
    pub allowed: Box<dyn FnMut() -> bool + Send>,
}

/// Watches the clipboard in a thread of its own, until this is dropped. A text that was copied
/// through this stays there.
pub struct Clipboard {
    orders: Arc<Orders>,
    done: Receiver<()>,
}

struct Orders {
    all: Mutex<All>,
    bell: OwnedFd,
}

#[derive(Default)]
struct All {
    /// What we should copy.
    text: Option<Text>,
    /// What we have copied, while nobody else has.
    ours: Option<Arc<Text>>,
    stop: bool,
}

impl Orders {
    fn new() -> io::Result<Self> {
        let flags = EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK;
        Ok(Self {
            all: Mutex::default(),
            bell: eventfd(0, flags)?,
        })
    }

    fn lock(&self) -> MutexGuard<'_, All> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut All)) {
        change(&mut self.lock());
        // Can only fail when the counter is full, and then it rings already.
        let _ = rustix::io::write(&self.bell, &1_u64.to_ne_bytes());
    }
}

impl Clipboard {
    /// Uses the desktop of `hyprland`, or the one that this program belongs to. `changed` hears
    /// what others copy, or `None` for what is no text, is secret or may not be read. `failed`
    /// hears why this has ended by itself.
    ///
    /// Fails on desktops that let only the program in front copy.
    pub fn start(
        hyprland: Option<&Hyprland>,
        rules: Rules,
        mut changed: impl FnMut(Option<Copied>) + Send + 'static,
        failed: impl FnOnce(Error) + Send + 'static,
    ) -> Result<Self, Error> {
        let connection = match hyprland {
            Some(hyprland) => wayland::connect(hyprland)?,
            None => Connection::connect_to_env().map_err(wayland)?,
        };
        let orders = Arc::new(Orders::new().map_err(Error::Io)?);
        let (mut desk, queue) = Desk::new(connection, orders.clone(), rules)?;
        let (is_done, done) = mpsc::channel();
        let thread = thread::Builder::new().name("clipboard".into());
        let run = move || {
            let result = desk.run(queue, &mut changed, || ());
            let _ = is_done.send(());
            if let Err(e) = result {
                failed(e);
            }
        };
        thread.spawn(run).map_err(Error::Io)?;
        Ok(Self { orders, done })
    }

    /// Copies what it gets, without waiting for that.
    pub fn paste(&self) -> impl Fn(Text) + Send + 'static {
        let orders = self.orders.clone();
        move |text| orders.change(|all| all.text = Some(text))
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // Another program hands it out from now on. That one comes first, so that there is always
        // something to paste. A desktop that hangs must not hold us up.
        let ours = self.orders.lock().ours.clone();
        if let Some(text) = ours {
            let (is_copied, copied) = mpsc::channel();
            thread::spawn(move || is_copied.send(copy(text.as_str()).is_ok()));
            let _ = copied.recv_timeout(FAREWELL);
        }
        self.orders.change(|all| all.stop = true);
        let _ = self.done.recv_timeout(FAREWELL);
    }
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
/// be pasted. Returns when something else was copied. Fails on desktops that let only the program
/// in front copy.
pub fn hand_out_input() -> Result<(), Error> {
    let mut text = String::new();
    let input = io::stdin().take(MAX_COPY as u64 + 1);
    let read = { input }.read_to_string(&mut text);
    read.map_err(|e| Error::Wayland(format!("no text to copy: {e}")))?;
    let text = match Copied::new(text) {
        Some(Copied::Text(text)) => text,
        Some(Copied::TooLong) => return Err(Error::Wayland("too much text to copy".into())),
        None => return Err(Error::Wayland("no text to copy".into())),
    };
    let orders = Arc::new(Orders::new().map_err(Error::Io)?);
    orders.change(|all| all.text = Some(text));
    let rules = Rules {
        before: false,
        allowed: Box::new(|| true),
    };
    let connection = Connection::connect_to_env().map_err(wayland)?;
    let (mut desk, queue) = Desk::new(connection, orders, rules)?;
    desk.only_gives = true;
    desk.run(queue, &mut |_| (), || {
        let mut out = io::stdout();
        let _ = out.write_all(b"\n").and_then(|()| out.flush());
    })
}

/// There are two protocols for this. Both are the same, except for their names.
enum Device {
    Ext(ExtDataControlManagerV1, ExtDataControlDeviceV1),
    Wlr(ZwlrDataControlManagerV1, ZwlrDataControlDeviceV1),
}

#[derive(PartialEq)]
enum Offer {
    Ext(ExtDataControlOfferV1),
    Wlr(ZwlrDataControlOfferV1),
}

impl Offer {
    fn receive(&self, kind: &str, to: BorrowedFd<'_>) {
        match self {
            Self::Ext(offer) => offer.receive(kind.into(), to),
            Self::Wlr(offer) => offer.receive(kind.into(), to),
        }
    }

    fn destroy(&self) {
        match self {
            Self::Ext(offer) => offer.destroy(),
            Self::Wlr(offer) => offer.destroy(),
        }
    }
}

#[derive(PartialEq)]
enum Source {
    Ext(ExtDataControlSourceV1),
    Wlr(ZwlrDataControlSourceV1),
}

impl Source {
    fn destroy(&self) {
        match self {
            Self::Ext(source) => source.destroy(),
            Self::Wlr(source) => source.destroy(),
        }
    }
}

/// What the desktop has told.
#[derive(Default)]
struct State {
    /// Everything that is offered, with the kinds. At most a few: most are gone at once.
    offers: Vec<(Offer, Vec<String>)>,
    /// What can be pasted now, if that is new.
    selection: Option<Option<Offer>>,
    /// Programs that paste what we have copied.
    asked: Vec<(OwnedFd, Arc<Text>)>,
    /// Somebody else has copied something after these.
    replaced: Vec<Source>,
    over: bool,
}

impl State {
    fn forget(&mut self, offer: &Offer) {
        offer.destroy();
        self.offers.retain(|(other, _)| other != offer);
    }
}

/// A text on its way from the program that has copied it.
struct Reading {
    from: io::PipeReader,
    data: Vec<u8>,
    since: Instant,
}

/// A text on its way to a program that pastes it.
struct Giving {
    to: File,
    text: Arc<Text>,
    done: usize,
}

struct Desk {
    connection: Connection,
    handle: QueueHandle<State>,
    device: Device,
    state: State,
    orders: Arc<Orders>,
    rules: Rules,
    /// Marks what this program has copied, which it does not have to hear about.
    mark: String,
    /// What can be pasted now, if it is from us.
    source: Option<Source>,
    /// What we should copy, until that is allowed.
    waiting: Option<Text>,
    reading: Option<Reading>,
    giving: Vec<Giving>,
    /// This program only hands out one text, and ends after that.
    only_gives: bool,
}

impl Desk {
    fn new(
        connection: Connection,
        orders: Arc<Orders>,
        rules: Rules,
    ) -> Result<(Self, EventQueue<State>), Error> {
        let (globals, mut queue) = registry_queue_init::<State>(&connection).map_err(wayland)?;
        let handle = queue.handle();
        let seat: WlSeat = globals.bind(&handle, 1..=1, ()).map_err(wayland)?;
        let device = if let Ok(manager) = globals.bind(&handle, 1..=1, ()) {
            let manager: ExtDataControlManagerV1 = manager;
            let device = manager.get_data_device(&seat, &handle, ());
            Device::Ext(manager, device)
        } else {
            let manager: ZwlrDataControlManagerV1 =
                globals.bind(&handle, 1..=1, ()).map_err(|_| {
                    Error::Wayland("only the program in front can use the clipboard here".into())
                })?;
            let device = manager.get_data_device(&seat, &handle, ());
            Device::Wlr(manager, device)
        };
        let mut state = State::default();
        // Brings what can be pasted now, if there is anything. Whatever comes later is new.
        queue.roundtrip(&mut state).map_err(wayland)?;
        if !rules.before
            && let Some(Some(old)) = state.selection.take()
        {
            state.forget(&old);
        }
        let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let time = time.map_or(0, |time| time.as_nanos());
        let desk = Self {
            connection,
            handle,
            device,
            state,
            orders,
            rules,
            mark: format!("application/x-remote-{}-{time}", std::process::id()),
            source: None,
            waiting: None,
            reading: None,
            giving: Vec::new(),
            only_gives: false,
        };
        Ok((desk, queue))
    }

    /// Until somebody wants it to stop. `ready` is called once the first text was copied.
    fn run(
        &mut self,
        mut queue: EventQueue<State>,
        changed: &mut dyn FnMut(Option<Copied>),
        ready: impl FnOnce(),
    ) -> Result<(), Error> {
        let mut ready = Some(ready);
        loop {
            queue.dispatch_pending(&mut self.state).map_err(wayland)?;
            if self.state.over {
                return Err(Error::Wayland("the desktop closed the clipboard".into()));
            }
            let mut orders = self.orders.lock();
            if orders.stop {
                return Ok(());
            }
            if let Some(text) = orders.text.take() {
                self.waiting = Some(text);
            }
            drop(orders);
            self.look(changed);
            if self.waiting.is_some() && (self.rules.allowed)() {
                self.copy();
                if let Some(ready) = ready.take() {
                    queue.roundtrip(&mut self.state).map_err(wayland)?;
                    ready();
                    continue;
                }
            }
            if self.only_gives && self.source.is_none() && self.giving.is_empty() {
                return Ok(());
            }
            self.wait(&mut queue, changed)?;
        }
    }

    /// Looks at what the desktop has told.
    fn look(&mut self, changed: &mut dyn FnMut(Option<Copied>)) {
        for source in std::mem::take(&mut self.state.replaced) {
            source.destroy();
            if self.source.as_ref() == Some(&source) {
                self.source = None;
                self.orders.lock().ours = None;
            }
        }
        for (to, text) in std::mem::take(&mut self.state.asked) {
            if self.giving.len() < MAX_GIVING {
                let (to, done) = (File::from(to), 0);
                self.giving.push(Giving { to, text, done });
            }
        }
        let Some(selection) = self.state.selection.take() else {
            return;
        };
        // What was copied before does not matter any more.
        self.reading = None;
        let offer = selection.and_then(|offer| {
            let mut all = self.state.offers.iter();
            let kinds = all.find(|(other, _)| *other == offer)?.1.clone();
            Some((offer, kinds))
        });
        let (offer, kinds) = match offer {
            Some((offer, kinds)) if kinds.contains(&self.mark) => {
                return self.state.forget(&offer);
            }
            Some(both) => both,
            None => return changed(None),
        };
        if !self.only_gives && !is_secret(&kinds) && (self.rules.allowed)() {
            self.reading = best(&kinds).and_then(|kind| {
                // Without a pipe, there is nothing to paste.
                let (from, to) = io::pipe().ok()?;
                offer.receive(kind, to.as_fd());
                // The other program gets our end, and has to be the only one with it.
                let _ = self.connection.flush();
                Some(Reading {
                    from,
                    data: Vec::new(),
                    since: Instant::now(),
                })
            });
        }
        self.state.forget(&offer);
        if self.reading.is_none() {
            changed(None);
        }
    }

    /// Offers what we should copy to everybody who pastes.
    fn copy(&mut self) {
        let Some(text) = self.waiting.take().map(Arc::new) else {
            return;
        };
        let (handle, kinds) = (&self.handle, KINDS.iter().copied().chain([&*self.mark]));
        // The old one is destroyed when the desktop says that it was replaced.
        self.source = Some(match &self.device {
            Device::Ext(manager, device) => {
                let source = manager.create_data_source(handle, text.clone());
                kinds.for_each(|kind| source.offer(kind.into()));
                device.set_selection(Some(&source));
                Source::Ext(source)
            }
            Device::Wlr(manager, device) => {
                let source = manager.create_data_source(handle, text.clone());
                kinds.for_each(|kind| source.offer(kind.into()));
                device.set_selection(Some(&source));
                Source::Wlr(source)
            }
        });
        // A text that somebody else has copied meanwhile is gone.
        self.reading = None;
        self.orders.lock().ours = Some(text);
    }

    /// Waits until something can go on, and does that.
    fn wait(
        &mut self,
        queue: &mut EventQueue<State>,
        changed: &mut dyn FnMut(Option<Copied>),
    ) -> Result<(), Error> {
        match self.connection.flush() {
            Ok(()) => {}
            // The socket is full for a moment; the next round tries again.
            Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(wayland(e)),
        }
        let Some(guard) = queue.prepare_read() else {
            return Ok(());
        };
        let patience = self.reading.as_ref();
        let patience = patience.map(|r| PATIENCE.saturating_sub(r.since.elapsed()));
        let look = self.waiting.is_some().then_some(LOOK);
        let limit = patience.into_iter().chain(look).min();
        let limit = limit.map(|limit| Timespec {
            tv_sec: limit.as_secs() as i64,
            tv_nsec: i64::from(limit.subsec_nanos()),
        });
        let socket = guard.connection_fd();
        let mut fds = vec![
            PollFd::new(&socket, PollFlags::IN),
            PollFd::new(&self.orders.bell, PollFlags::IN),
        ];
        let giving = self.giving.iter();
        fds.extend(giving.map(|one| PollFd::new(&one.to, PollFlags::OUT)));
        let reading = self.reading.as_ref();
        fds.extend(reading.map(|one| PollFd::new(&one.from, PollFlags::IN)));
        match poll(&mut fds, limit.as_ref()) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(Error::Io(e.into())),
        }
        let is_ready: Vec<_> = fds.iter().map(|fd| !fd.revents().is_empty()).collect();
        drop(fds);
        if is_ready[0] {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(wayland(e)),
            }
        } else {
            drop(guard);
        }
        if is_ready[1] {
            let _ = rustix::io::read(&self.orders.bell, &mut [0; 8]);
        }
        let mut ready = is_ready[2..].iter();
        self.giving.retain_mut(|one| match ready.next() {
            Some(true) => one.go_on(),
            _ => true,
        });
        if let Some(reading) = &mut self.reading {
            let end = match ready.next() {
                Some(true) => reading.go_on(),
                _ => (reading.since.elapsed() >= PATIENCE).then_some(None),
            };
            if let Some(copied) = end {
                self.reading = None;
                // It may have been locked meanwhile.
                changed(copied.filter(|_| (self.rules.allowed)()));
            }
        }
        Ok(())
    }
}

impl Giving {
    /// Writes as much as the pipe takes now. Returns whether there is more.
    fn go_on(&mut self) -> bool {
        let left = &self.text.as_str().as_bytes()[self.done..];
        match self.to.write(&left[..left.len().min(PIECE)]) {
            Ok(count) => {
                self.done += count;
                count > 0 && self.done < self.text.as_str().len()
            }
            Err(e) => e.kind() == io::ErrorKind::Interrupted,
        }
    }
}

impl Reading {
    /// Reads what there is now. Returns what was copied once that is clear.
    fn go_on(&mut self) -> Option<Option<Copied>> {
        let mut data = [0; 64 * 1024];
        match self.from.read(&mut data) {
            Ok(0) => {
                let text = String::from_utf8(std::mem::take(&mut self.data));
                Some(text.ok().and_then(Copied::new))
            }
            Ok(count) => {
                self.data.extend_from_slice(&data[..count]);
                (self.data.len() > MAX_COPY).then_some(Some(Copied::TooLong))
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => None,
            Err(_) => Some(None),
        }
    }
}

fn is_secret(kinds: &[String]) -> bool {
    kinds.iter().any(|kind| kind == SECRET)
}

/// The best kind of text among these, as the other program calls it.
fn best(kinds: &[String]) -> Option<&String> {
    let find = |wanted: &&str| kinds.iter().find(|kind| kind.eq_ignore_ascii_case(wanted));
    KINDS.iter().find_map(find)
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

macro_rules! protocol {
    ($name:ident, $source:ident, $sources:ident, $device:ident, $devices:ident, $offer:ident, $offers:ident) => {
        impl Dispatch<$source, Arc<Text>> for State {
            fn event(
                state: &mut Self,
                source: &$source,
                event: $sources::Event,
                text: &Arc<Text>,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    $sources::Event::Send { fd, .. } => state.asked.push((fd, text.clone())),
                    $sources::Event::Cancelled => {
                        state.replaced.push(Source::$name(source.clone()));
                    }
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
                    $devices::Event::DataOffer { id } => {
                        state.offers.push((Offer::$name(id), Vec::new()));
                    }
                    $devices::Event::Selection { id } => {
                        let new = id.map(Offer::$name);
                        if let Some(Some(old)) = state.selection.replace(new) {
                            state.forget(&old);
                        }
                    }
                    // What was only marked with the mouse is nobody's business.
                    $devices::Event::PrimarySelection { id: Some(id) } => {
                        state.forget(&Offer::$name(id));
                    }
                    $devices::Event::Finished => state.over = true,
                    _ => {}
                }
            }

            event_created_child!(State, $device, [
                $devices::EVT_DATA_OFFER_OPCODE => ($offer, ()),
            ]);
        }

        impl Dispatch<$offer, ()> for State {
            fn event(
                state: &mut Self,
                offer: &$offer,
                event: $offers::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                let $offers::Event::Offer { mime_type } = event else {
                    return;
                };
                let ours = Offer::$name(offer.clone());
                let found = state.offers.iter_mut().find(|(other, _)| *other == ours);
                if let Some((_, kinds)) = found
                    && (kinds.len() < MAX_KINDS || mime_type == SECRET)
                {
                    kinds.push(mime_type);
                }
            }
        }
    };
}

protocol!(
    Ext,
    ExtDataControlSourceV1,
    ext_data_control_source_v1,
    ExtDataControlDeviceV1,
    ext_data_control_device_v1,
    ExtDataControlOfferV1,
    ext_data_control_offer_v1
);
protocol!(
    Wlr,
    ZwlrDataControlSourceV1,
    zwlr_data_control_source_v1,
    ZwlrDataControlDeviceV1,
    zwlr_data_control_device_v1,
    ZwlrDataControlOfferV1,
    zwlr_data_control_offer_v1
);
delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ExtDataControlManagerV1);
delegate_noop!(State: ZwlrDataControlManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(all: &[&str]) -> Vec<String> {
        all.iter().map(|kind| (*kind).to_owned()).collect()
    }

    #[test]
    fn the_best_kind_of_text_is_taken() {
        let all = kinds(&[
            "STRING",
            "text/html",
            "text/plain;charset=UTF-8",
            "text/plain",
        ]);
        assert_eq!(best(&all).unwrap(), "text/plain;charset=UTF-8");
        assert_eq!(best(&kinds(&["image/png", "text/html"])), None);
        assert!(is_secret(&kinds(&["text/plain", SECRET])) && !is_secret(&all));
    }

    #[test]
    fn whoever_reads_slowly_still_gets_everything() {
        let text = "line ø\n".repeat(100_000);
        let Some(Copied::Text(copied)) = Copied::new(text.clone()) else {
            unreachable!();
        };
        let (mut from, to) = io::pipe().unwrap();
        let mut giving = Giving {
            to: File::from(OwnedFd::from(to)),
            text: Arc::new(copied),
            done: 0,
        };
        let reader = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            let mut all = String::new();
            from.read_to_string(&mut all).unwrap();
            all
        });
        while giving.go_on() {}
        drop(giving);
        assert!(reader.join().unwrap() == text);
    }

    #[test]
    fn a_text_ends_at_the_limit() {
        let read = |data: Vec<u8>| {
            let (from, mut to) = io::pipe().unwrap();
            let writer = thread::spawn(move || to.write_all(&data));
            let mut reading = Reading {
                from,
                data: Vec::new(),
                since: Instant::now(),
            };
            let end = loop {
                if let Some(end) = reading.go_on() {
                    break end;
                }
            };
            drop(reading);
            let _ = writer.join().unwrap();
            end
        };
        assert_eq!(read(b"a".repeat(MAX_COPY * 3)), Some(Copied::TooLong));
        assert_eq!(read("ø".into()), Copied::new("ø".into()));
        assert_eq!(read(vec![0xff, 0xfe]), None);
        assert_eq!(read(Vec::new()), None);
    }
}
