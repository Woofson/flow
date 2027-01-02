//! The commands on Windows.

use std::{
    error::Error,
    fs::File,
    io::{self, Read},
    os::windows::io::AsHandle,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use flow_core::{
    capture::Capture,
    display::{DisplayBackend, VirtualDisplay},
    encode::EncoderConfig,
    input::InputThread,
    link::{NetworkEnd, ScreenEnd, Show},
    show::{End, stream},
};
use flow_encode::{
    card::CardEncoder,
    nvidia::{Wish, ask_driver},
};
use flow_platform_windows::{
    awake::Awake,
    capture::{DesktopCapture, ScreenCapture},
    clipboard::{Clipboard, Rules},
    controls::{DesktopControls, LastMove, ScreenSize},
    desktop::{self, CoverWatch, Lock, LockWatch, Watch, session_ends},
    duplicate::Duplicate,
    gpu::{self, Gpu, Maker},
    installed,
    layout::use_only_virtual,
    main_screen,
    manager::{Manager, Question, beat, end_if_it_hangs},
    parts::{Lines, News, given},
    pointer::PointerWatch,
    rights::is_administrator,
    service,
    sound::HostSound,
    system::{graphics_memory_mib, normal_memory_kb, see_real_pixels, wait_precisely},
    test_picture::TestPicture,
    virtual_screen::{VirtualScreen, VirtualScreenBackend, guard_managed},
};
pub use flow_platform_windows::{
    menu,
    private_files::*,
    system::{host_name, now},
    tray,
};
use flow_proto::control::{Capability, Pointer, Special};

use crate::{
    Command as HostCommand, LinkArgs, ServeArgs, display, input_failed, manage, may_fall_asleep,
    network::Network,
    no_clipboard, no_sound,
    record::{Memory, Options, System, record},
    recording::Recording,
    say,
    serve::{self, SHOWN, serve},
};

pub use flow_platform_windows::{clipboard::open_link, system::system_details};

/// What runs on this computer.
pub fn about() -> flow_proto::control::System {
    flow_proto::control::System {
        kind: flow_proto::control::System::WINDOWS,
        name: flow_platform_windows::system::system_name(),
    }
}

/// Whether the desktop is light.
pub fn is_light(window: &winit::window::Window) -> bool {
    window.theme() == Some(winit::window::Theme::Light)
}

/// Besides video, and input unless the user does not want that.
/// `managed` is for the installed host, and only that can press Ctrl+Alt+Del.
pub fn capabilities(managed: bool, ctrl_alt_del: bool) -> Vec<Capability> {
    let mut all = vec![
        Capability::SOUND,
        Capability::LOCK,
        Capability::LIMIT,
        Capability::CLIPBOARD,
    ];
    if ctrl_alt_del {
        all.push(Capability::CTRL_ALT_DEL);
    }
    // The others show the main screen as it is.
    if managed || is_administrator() {
        all.push(Capability::RESIZE);
    }
    all
}

/// Does what the client has asked for, whatever has the screen now. `manager` is the one of
/// the installed host.
fn act(client: &Show, options: &serve::Options, manager: Option<&Manager>) {
    for special in client.specials() {
        let result = match (special, manager) {
            // The network part should not have passed it on.
            _ if options.view_only || !client.controls => return,
            (Special::Lock, _) => desktop::lock().map_err(|e| e.to_string()),
            (Special::CtrlAltDel, Some(manager)) => {
                manager.ask(Question::CtrlAltDel).map_err(|e| e.to_string())
            }
            (Special::CtrlAltDel, None) => continue,
        };
        match (result, special) {
            (Err(e), Special::Lock) => say(&format!("this computer could not be locked: {e}")),
            (Err(e), _) => say(&format!("Ctrl+Alt+Del did not work: {e}")),
            (Ok(()), Special::Lock) => say("locks this computer for the client"),
            (Ok(()), _) => {}
        }
    }
}

pub fn run(command: HostCommand) -> Result<(), Box<dyn Error>> {
    // Every part that looks at a screen starts here.
    see_real_pixels();
    let command = match command {
        HostCommand::Service(_) => return Ok(service::run(manage::run)?),
        HostCommand::Desktop(args) => return desktop(&args),
        HostCommand::Guard {
            managed: true,
            lock,
            from_afar,
            ..
        } => return Ok(guard_managed(lock, from_afar)?),
        HostCommand::Guard {
            main_screen: true, ..
        } => return Ok(main_screen::guard()?),
        // The virtual display needs those rights.
        HostCommand::Serve(args) if !is_administrator() => return serve_main_screen(&args),
        HostCommand::Protected(args) => return protected(&args),
        HostCommand::SignIn(args) => return sign_in(&args),
        HostCommand::OnlyVirtual { mode } => {
            desktop::enter()?;
            return Ok(use_only_virtual(mode)?);
        }
        command => command,
    };
    let backend = VirtualScreenBackend::new(|| guard_command(&[]))?;
    match command {
        HostCommand::Display(args) => {
            let stopped = display::stop_signal()?;
            display::hold(&backend, &args, &stopped)
        }
        HostCommand::Capture(args) => {
            avoid_power_saving(say);
            let stopped = display::stop_signal()?;
            let options = args.options();
            let mut display = display::create(&backend, options.mode)?;
            let result = capture(display.name(), &options, &stopped);
            display::remove(&mut display)?;
            result
        }
        HostCommand::Serve(args) => {
            if args.from_menu {
                tray::leave_terminal();
            }
            avoid_power_saving(say);
            let stopped = display::stop_signal()?;
            let network = Network::start(now)?;
            serve_with(&args, &backend, None, false, network.end(), &stopped).map(drop)
        }
        HostCommand::Guard { .. } => Ok(backend.guard()?),
        _ => unreachable!("main handles the other commands"),
    }
}

/// Shows the main screen as it is, with the rights of an ordinary user.
fn serve_main_screen(args: &ServeArgs) -> Result<(), Box<dyn Error>> {
    if args.from_menu {
        tray::leave_terminal();
    }
    avoid_power_saving(say);
    main_screen::clean_up();
    let stopped = display::stop_signal()?;
    let network = Network::start(now)?;
    say("without administrator rights, clients see the main screen as it is");
    say(
        "they cannot answer prompts for permission, unlock this computer or use programs that \
         run as administrator; \"remote-host install\" makes that possible",
    );
    let options = args.options();
    serve(&options, network.end(), &stopped, |client, stop| {
        let _awake = Awake::start().inspect_err(may_fall_asleep);
        let session = main_screen::Session::start(guard_command(&["--main-screen"])?)?;
        let sound = sound(args.speakers, client);
        let copies = clipboard(options.view_only, client);
        let covers = client.news();
        let watch = CoverWatch::start(!options.view_only, move |cover| covers.covered(cover))?;
        let result = show_main_screen(&options, client, stop);
        drop((watch, copies));
        if let Some(sound) = sound {
            say(&format!("sound: {} samples missed", sound.missed()));
        }
        drop(session);
        result
    })?;
    Ok(())
}

/// Starts again whenever the screen changes. The client stays connected.
fn show_main_screen(
    options: &serve::Options,
    client: &mut Show,
    stop: &mut dyn FnMut() -> bool,
) -> Result<End, Box<dyn Error>> {
    let mut hands = Hands::default();
    let mut has_shown = false;
    let mut since = Instant::now();
    loop {
        let start = Instant::now();
        let mut shows = false;
        let error = match main_screen_once(options, client, &mut hands, &mut shows, stop) {
            Ok(Some(end)) => return Ok(end),
            Ok(None) => None,
            Err(error) => Some(error),
        };
        has_shown |= shows;
        if shows && start.elapsed() > HELD_ON {
            since = Instant::now();
        }
        if let Some(error) = error {
            // Another user may have the screen then, for as long as they like.
            let locked = desktop::is_locked_within(Duration::ZERO);
            if locked {
                since = Instant::now();
            }
            // Anything can go wrong while the screens change, but not at the start.
            let hope = has_shown || locked || may_pass(&*error);
            if !hope || since.elapsed() > SIGNING_IN {
                return Err(error);
            }
        }
        act(client, options, None);
        if let Some(reason) = client.end_reason() {
            return Ok(End::Gone(reason));
        }
        if stop() {
            return Ok(End::Stopped);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// A screen that was shown for this long has not failed at once.
const HELD_ON: Duration = Duration::from_secs(2);
/// How often to look whether the main screen is still the same.
const SAME: Duration = Duration::from_millis(250);

/// The mouse and keyboard of a client, which stay the same when the screen changes.
#[derive(Default)]
struct Hands(Option<(InputThread, ScreenSize, LastMove)>);

impl Hands {
    /// Lets the client use them on this screen, if it can and may. The pointer is shown
    /// until the result is dropped.
    fn on(
        &mut self,
        gpu: &Gpu,
        view_only: bool,
        client: &mut Show,
    ) -> Result<Option<PointerWatch>, Box<dyn Error>> {
        if self.0.is_none()
            && !view_only
            && let Some(inputs) = client.take_inputs()
        {
            let controls = DesktopControls::new(gpu);
            let (size, last_move) = (controls.size(), controls.last_move());
            let thread = InputThread::start(inputs, controls, input_failed)?;
            self.0 = Some((thread, size, last_move));
        }
        let Some((_, size, last_move)) = &self.0 else {
            return Ok(None);
        };
        size.set(gpu);
        let (look, held) = (client.news(), client.news());
        Ok(Some(PointerWatch::start(
            gpu,
            last_move.clone(),
            move |new| look.look(new),
            move |new| held.held(new),
        )?))
    }
}

/// `None` if the screen has changed.
fn main_screen_once(
    options: &serve::Options,
    client: &mut Show,
    hands: &mut Hands,
    shows: &mut bool,
    stop: &mut dyn FnMut() -> bool,
) -> Result<Option<End>, Box<dyn Error>> {
    let gpu = Gpu::of_main_screen()?;
    let mode = gpu.mode()?;
    let config = EncoderConfig {
        mode,
        bits_per_second: client.bits_per_second(),
    };
    let mut encoder = CardEncoder::new(&gpu, config)?;
    say(&format!("encoding with {}", encoder.name()));
    let mut capture = DesktopCapture::start(&gpu, true)?;
    client.shows(mode)?;
    say(&format!("showing the main screen at {mode}"));
    let picture = if options.test_picture {
        Some(TestPicture::show(gpu.name()?.as_str(), options.key_test)?)
    } else {
        None
    };
    let _pointer = hands.on(&gpu, options.view_only, client)?;
    *shows = true;
    let mut looked = Instant::now();
    let mut has_changed = false;
    let result = stream(client, &mut capture, &mut encoder, || {
        if looked.elapsed() >= SAME {
            looked = Instant::now();
            has_changed = !gpu.is_main();
        }
        act(client, options, None);
        has_changed || stop()
    });
    say(&format!("captured too late: {}", capture.dropped()));
    if let Some(picture) = picture {
        picture.finish()?;
    }
    match result {
        _ if has_changed => Ok(None),
        Err(error) if screen_changed(&*error) => Ok(None),
        result => result.map(Some),
    }
}

/// The part of the installed host that runs on the desktop of the user, until the manager
/// wants it to end.
fn desktop(args: &LinkArgs) -> Result<(), Box<dyn Error>> {
    let Lines {
        show,
        orders,
        ask,
        life,
    } = Lines::open(&args.link)?;
    // It looks every millisecond whether there is room again.
    wait_precisely();
    let stopped = end_with(life)?;
    let manager = Manager::new(ask);
    manager.show_life()?;
    let guard = || {
        let mut command = guard_command(&["--managed"])?;
        // The same rule as here.
        let options = std::env::args_os().skip_while(|option| option != "--lock");
        command.args(options.take(2));
        command.args(std::env::args_os().filter(|option| option == "--from-afar"));
        Ok(command)
    };
    let backend = VirtualScreenBackend::managed(manager.clone(), guard);
    // What a user who signed out in the middle of a session has left.
    backend.remove_leftovers()?;
    let network = ScreenEnd::new(orders, show, now)?;
    network.ready()?;
    let (serve, afar) = (&args.serve, args.from_afar);
    if serve_with(serve, &backend, Some(&manager), afar, &network, &stopped)? {
        manager.ask(Question::Stop)?;
    }
    Ok(())
}

/// Another part takes over the client.
static HANDS_OVER: AtomicBool = AtomicBool::new(false);

fn hands_over() -> bool {
    // Windows may end us before the manager knows that the user signs out.
    HANDS_OVER.load(Ordering::Relaxed) || session_ends()
}

/// The end comes when the manager wants that, or is gone. If it says anything, another part
/// takes over.
fn end_with(mut life: File) -> io::Result<Receiver<()>> {
    let (stop, stopped) = mpsc::channel();
    thread::Builder::new().name("life".into()).spawn(move || {
        if matches!(life.read(&mut [0]), Ok(1)) {
            HANDS_OVER.store(true, Ordering::Relaxed);
        }
        let _ = stop.send(());
    })?;
    Ok(stopped)
}

/// The part of the installed host that is there while nobody is signed in. It only sets up
/// the screen. The protected part shows it, and has the mouse and keyboard.
fn sign_in(args: &LinkArgs) -> Result<(), Box<dyn Error>> {
    let Lines {
        show,
        orders,
        ask,
        life,
    } = Lines::open(&args.link)?;
    let stopped = end_with(life)?;
    let manager = Manager::new(ask);
    manager.show_life()?;
    let backend = VirtualScreenBackend::without_guard(manager.clone());
    let network = ScreenEnd::new(orders, show, now)?;
    network.ready()?;
    let options = serve::Options {
        // There is no desktop for it, and this part can start no programs.
        icon: false,
        beat,
        hands_over,
        ..args.serve.options()
    };
    serve(&options, &network, &stopped, |client, stop| {
        let _awake = Awake::start().inspect_err(may_fall_asleep);
        let mut display = match create_display(&backend, client, SIGNING_IN, stop)? {
            Ok(display) => display,
            Err(end) => return Ok(end),
        };
        let watch = Watch::always(manager.clone(), |e| {
            say(&format!("the client cannot see the sign-in screen: {e}"));
        })?;
        let end = loop {
            act(client, &options, Some(&manager));
            if stop() {
                break End::Stopped;
            }
            if let Some(reason) = client.end_reason() {
                break End::Gone(reason);
            }
            thread::sleep(Duration::from_millis(10));
        };
        drop(watch);
        display::remove(&mut display)?;
        Ok(end)
    })?;
    Ok(())
}

/// The part of the installed host that shows what only the system itself can see. It runs
/// as long as Windows shows that, or until the client is gone.
fn protected(args: &LinkArgs) -> Result<(), Box<dyn Error>> {
    let Lines {
        show,
        orders,
        // Not used, but the manager waits until all of them are open.
        ask: _ask,
        mut life,
    } = Lines::open(&args.link)?;
    wait_precisely();
    end_if_it_hangs(PROTECTED_LOOKS)?;
    let (stop, stopped) = mpsc::channel();
    thread::Builder::new().name("life".into()).spawn(move || {
        let _ = life.read(&mut [0]);
        let _ = stop.send(());
    })?;
    // Everything below belongs to this desktop, and so does every thread that it starts.
    let Some(place) = desktop::enter()? else {
        return Ok(());
    };
    let network = ScreenEnd::new(orders, show, now)?;
    // It comes at once, or there is no client any more.
    let Some(mut client) = network.next(Duration::from_secs(1))? else {
        return Ok(());
    };
    let gpu = Gpu::of_desktop()?;
    if gpu.size() != (client.mode.width(), client.mode.height()) {
        return Err("the screen has another size than the client".into());
    }
    let config = EncoderConfig {
        mode: client.mode,
        bits_per_second: client.bits_per_second(),
    };
    let mut encoder = CardEncoder::new(&gpu, config)?;
    say(&format!("encoding with {}", encoder.name()));
    let mut capture = Duplicate::start(&gpu)?;
    let drawn = capture.drawn();
    let look = move |look| drawn.look(look);
    let control = control(&gpu, args.serve.view_only, &mut client, look)?;
    let mut stop = || {
        beat();
        !matches!(stopped.try_recv(), Err(TryRecvError::Empty)) || !place.has_screen()
    };
    let result = stream(&client, &mut capture, &mut encoder, &mut stop);
    // Nothing stays held, here or on the next desktop.
    drop(control);
    client.end("");
    match result {
        // It takes a moment until Windows says why.
        Err(_) if !place.has_screen() => Ok(()),
        result => result.map(drop),
    }
}

/// The protected part ends itself if it hangs for this many seconds.
const PROTECTED_LOOKS: u32 = 4;

/// For the network part of the installed host. It hears from the manager about each part
/// that has the screen, and about the two pipes that lead to it. It ends when the manager
/// says nothing more.
pub fn managed_end() -> io::Result<NetworkEnd> {
    // It looks every millisecond whether there is room again.
    wait_precisely();
    let end = NetworkEnd::changing();
    let others = end.others();
    thread::Builder::new()
        .name("others".into())
        .spawn(move || {
            for line in io::stdin().lines().map_while(Result::ok) {
                let done = match News::from_line(&line) {
                    Some(News::First(input, output)) => others.first(given(input), given(output)),
                    Some(News::Other(input, output)) => others.add(given(input), given(output)),
                    Some(News::Nobody) => {
                        others.nobody();
                        Ok(())
                    }
                    None => break,
                };
                if done.is_err() {
                    break;
                }
            }
            others.stop();
        })?;
    Ok(end)
}

/// Returns whether the user has stopped the host with the icon. `manager` is the one of the
/// installed host. `from_afar` says that the user may have signed in through it.
fn serve_with(
    args: &ServeArgs,
    backend: &VirtualScreenBackend,
    manager: Option<&Manager>,
    from_afar: bool,
    network: &ScreenEnd,
    stopped: &Receiver<()>,
) -> Result<bool, Box<dyn Error>> {
    let mut options = args.options();
    options.beat = beat;
    if manager.is_some() {
        options.hands_over = hands_over;
    }
    let afar = manager.filter(|_| from_afar && args.lock != Lock::Off);
    let afar = afar.map(|manager| Afar::start(manager.clone()));
    let afar = afar.transpose()?;
    serve(&options, network, stopped, |client, stop| {
        let _awake = Awake::start().inspect_err(may_fall_asleep);
        // If this ends before the computer is locked, `afar` does that later.
        let _here = afar.as_ref().map(Afar::client);
        let was = afar.as_ref().is_some_and(Afar::is_open);
        // Without the installed host, nobody can unlock it from far away.
        let lock = manager.map(|_| LockWatch::start(args.lock, was));
        let lock = lock.transpose()?;
        let patience = manager.map_or(Duration::ZERO, |_| SIGNING_IN);
        let mut display = match create_display(backend, client, patience, stop)? {
            Ok(display) => display,
            Err(end) => return Ok(end),
        };
        let sound = sound(args.speakers, client);
        let copies = clipboard(options.view_only, client);
        let watch = manager.filter(|_| !args.no_prompts).map(|manager| {
            Watch::start(manager.clone(), |e| {
                say(&format!("the client cannot see what Windows asks: {e}"));
            })
        });
        let covers = manager.is_none() || args.no_prompts;
        // Its rights reach the programs of administrators.
        let covers = covers.then(|| {
            let news = client.news();
            CoverWatch::start(false, move |cover| news.covered(cover)).inspect_err(|e| {
                say(&format!(
                    "the client is not told about prompts and locking: {e}"
                ));
            })
        });
        let result = show(&mut display, &options, client, (manager, patience), stop);
        drop((watch, covers, copies));
        if let Some(sound) = sound {
            say(&format!("sound: {} samples missed", sound.missed()));
        }
        let removed = display::remove(&mut display);
        // Not earlier: the old screens cannot be put back while it is locked.
        match lock.map(|lock| lock.finish()) {
            Some(Ok(true)) => say("locked this computer"),
            Some(Err(e)) => say(&format!("this computer may not be locked: {e}")),
            _ => {}
        }
        // Whoever signs out leaves nothing to lock.
        if let Some(afar) = afar.as_ref().filter(|_| !hands_over()) {
            afar.look();
        }
        removed?;
        result
    })
}

fn may_pass(error: &(dyn Error + 'static)) -> bool {
    let ours = error.downcast_ref::<flow_platform_windows::Error>();
    ours.is_some_and(flow_platform_windows::Error::may_pass)
}

/// Switches the virtual display on, and tries again for some time if the screens are not
/// ready. The inner error says that the session is over before that.
fn create_display(
    backend: &VirtualScreenBackend,
    client: &Show,
    patience: Duration,
    stop: &mut dyn FnMut() -> bool,
) -> Result<Result<VirtualScreen, End>, Box<dyn Error>> {
    let begin = Instant::now();
    loop {
        let error = match display::create(backend, client.mode) {
            Ok(display) => return Ok(Ok(display)),
            Err(error) => error,
        };
        if begin.elapsed() >= patience || !may_pass(&*error) {
            return Err(error);
        }
        if let Some(reason) = client.end_reason() {
            return Ok(Err(End::Gone(reason)));
        }
        if stop() {
            return Ok(Err(End::Stopped));
        }
        say(&format!("trying again: {error}"));
        thread::sleep(Duration::from_millis(300));
    }
}

/// Somebody signed in from far away, so nobody may be sitting in front of the computer. It
/// has to be locked once, however the sessions end: the client may be gone before there is a
/// desktop, or that may fail.
struct Afar(Arc<Open>);

struct Open {
    /// It was not locked since then.
    open: AtomicBool,
    client: AtomicBool,
    manager: Manager,
}

/// A client is there, until this is dropped.
struct Here(Arc<Open>);

impl Afar {
    /// Locks the computer when no client was there for some time.
    fn start(manager: Manager) -> io::Result<Self> {
        let open = Arc::new(Open {
            open: AtomicBool::new(true),
            client: AtomicBool::new(false),
            manager,
        });
        let ours = open.clone();
        thread::Builder::new().name("lock".into()).spawn(move || {
            let mut alone = Instant::now();
            while ours.open.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(100));
                if ours.client.load(Ordering::Relaxed) {
                    alone = Instant::now();
                } else if alone.elapsed() >= NOBODY_CAME {
                    if let Err(e) = desktop::lock() {
                        say(&format!("this computer may not be locked: {e}"));
                    }
                    if ours.look() {
                        say("this computer is locked, because no client came");
                    }
                    // For another try, if that did not work.
                    alone = Instant::now();
                }
            }
        })?;
        Ok(Self(open))
    }

    fn client(&self) -> Here {
        self.0.client.store(true, Ordering::Relaxed);
        Here(self.0.clone())
    }

    fn is_open(&self) -> bool {
        self.0.open.load(Ordering::Relaxed)
    }

    /// To be called when the computer should be locked by now.
    fn look(&self) {
        self.0.look();
    }
}

impl Open {
    fn look(&self) -> bool {
        if self.open.load(Ordering::Relaxed) && desktop::is_locked_within(LOCKS) {
            self.open.store(false, Ordering::Relaxed);
            // The manager would start this part with `--from-afar` again if it fails.
            let _ = self.manager.ask(Question::Locked);
        }
        !self.open.load(Ordering::Relaxed)
    }
}

impl Drop for Here {
    fn drop(&mut self) {
        self.0.client.store(false, Ordering::Relaxed);
    }
}

/// While somebody signs in or out, Windows refuses for a moment to tell or change which
/// screens there are, and pictures of the desktop.
const SIGNING_IN: Duration = Duration::from_secs(20);
const NOBODY_CAME: Duration = Duration::from_secs(15);
/// Windows locks the computer in this time.
const LOCKS: Duration = Duration::from_secs(3);

/// Lets the client have what is copied here, and the other way round, if it may, until the
/// result is dropped.
fn clipboard(view_only: bool, client: &Show) -> Option<Clipboard> {
    if view_only || !client.copies() {
        return None;
    }
    let rules = Rules {
        before: false,
        // Windows would allow it even while it asks for permission.
        allowed: Box::new(desktop::is_open),
    };
    let news = client.news();
    let clipboard = Clipboard::start(rules, move |copied| news.copied(copied));
    let clipboard = clipboard.inspect_err(|e| no_clipboard(e)).ok()?;
    client.paste(clipboard.paste());
    Some(clipboard)
}

/// Without this, it still works, but every frame may take longer to encode.
pub fn avoid_power_saving(say: impl Fn(&str)) {
    if !gpu::cards().iter().any(|card| card.0 == Maker::Nvidia) {
        return;
    }
    match ask_driver(&[Wish::FullSpeed]) {
        Ok(true) => say("told the NVIDIA driver not to save power during a stream"),
        Ok(false) => {}
        Err(e) => say(&format!("the graphics card may save power: {e}")),
    }
}

/// The mouse, the keyboard and the sound go on when the screen gets another size, because
/// the client wants that, or because a game does.
fn show(
    display: &mut VirtualScreen,
    options: &serve::Options,
    client: &mut Show,
    (manager, mut patience): (Option<&Manager>, Duration),
    stop: &mut dyn FnMut() -> bool,
) -> Result<End, Box<dyn Error>> {
    let mut hands = Hands::default();
    let mut late = 0;
    // When the last change began, and how long the screen took.
    let mut change: Option<(Instant, Duration)> = None;
    let mut since = Instant::now();
    loop {
        let (gpu, mut capture) = match ready(display.name(), client, patience, &mut || {
            act(client, options, manager);
            stop()
        })? {
            Ok(both) => both,
            Err(end) => return Ok(end),
        };
        if gpu.size() != (client.mode.width(), client.mode.height()) {
            client.shows(gpu.mode()?)?;
        }
        let config = EncoderConfig {
            mode: client.mode,
            bits_per_second: client.bits_per_second(),
        };
        let mut encoder = CardEncoder::new(&gpu, config)?;
        say(&format!("encoding with {}", encoder.name()));
        let picture = if options.test_picture {
            Some(TestPicture::show(display.name(), options.key_test)?)
        } else {
            None
        };
        let pointer = hands.on(&gpu, options.view_only, client)?;
        if let Some((begin, screen)) = change {
            say(&format!(
                "changed the screen to {} in {} ms: {} for the screen, the rest for the capture and the encoder",
                client.mode,
                begin.elapsed().as_millis(),
                screen.as_millis()
            ));
        }
        let start = Instant::now();
        let mut wanted = None;
        let result = stream(client, &mut capture, &mut encoder, || {
            act(client, options, manager);
            if change.is_none() || start.elapsed() > SHOWN {
                let new = client.new_size().map(|mode| display.nearest(mode));
                wanted = new.filter(|mode| *mode != client.mode);
            }
            wanted.is_some() || stop()
        });
        let begin = Instant::now();
        late += capture.dropped();
        drop((pointer, capture, encoder));
        if let Some(picture) = picture {
            picture.finish()?;
        }
        if start.elapsed() > HELD_ON {
            since = Instant::now();
        }
        match (result, wanted) {
            (Ok(End::Stopped), Some(mode)) => {
                let screen = Instant::now();
                if let Err(e) = display.resize(mode) {
                    say(&format!("the screen cannot change to {mode}: {e}"));
                }
                change = Some((begin, screen.elapsed()));
            }
            (Err(error), _) if screen_changed(&*error) && since.elapsed() < SIGNING_IN => {
                change = Some((begin, Duration::ZERO));
                thread::sleep(Duration::from_millis(50));
            }
            (result, _) => {
                say(&format!("captured too late: {late}"));
                return result;
            }
        }
        // Windows needs a moment before all of it knows about the change.
        patience = patience.max(Duration::from_secs(3));
    }
}

/// The screen has another size, or was away for a moment.
fn screen_changed(error: &(dyn Error + 'static)) -> bool {
    use flow_platform_windows::Error::{Changed, Ended};
    matches!(error.downcast_ref(), Some(Changed | Ended))
}

/// Waits until the screen can be captured. The inner error says that the session is over
/// before that.
fn ready(
    screen: &str,
    client: &Show,
    patience: Duration,
    stop: &mut dyn FnMut() -> bool,
) -> Result<Result<(Gpu, DesktopCapture), End>, Box<dyn Error>> {
    let begin = Instant::now();
    let both = loop {
        // Both again: the screens may change while somebody signs in.
        let result = Gpu::of_screen(screen).and_then(|gpu| {
            let capture = DesktopCapture::start(&gpu, patience > Duration::ZERO)?;
            Ok((gpu, capture))
        });
        match result {
            Ok(both) => break both,
            Err(e) if begin.elapsed() >= patience => return Err(e.into()),
            Err(_) => {}
        }
        if let Some(reason) = client.end_reason() {
            return Ok(Err(End::Gone(reason)));
        }
        if stop() {
            return Ok(Err(End::Stopped));
        }
        thread::sleep(Duration::from_millis(50));
    };
    if begin.elapsed() > Duration::from_millis(500) {
        let waited = begin.elapsed().as_secs_f64();
        say(&format!("the desktop was ready after {waited:.1} s"));
    }
    Ok(Ok(both))
}

/// Sends the sound to the client, if it plays any, until the result is dropped.
fn sound(speakers: bool, client: &Show) -> Option<HostSound> {
    let sender = client.sound()?.inspect_err(|e| no_sound(e)).ok()?;
    HostSound::start(sender, speakers, no_sound)
        .inspect_err(|e| no_sound(e))
        .ok()
}

/// Lets the client use the mouse and keyboard, if it can and may, until the result is
/// dropped.
fn control(
    gpu: &Gpu,
    view_only: bool,
    client: &mut Show,
    change: impl Fn(Option<Pointer>) -> Option<Pointer> + Send + 'static,
) -> Result<Option<(InputThread, PointerWatch)>, Box<dyn Error>> {
    if view_only {
        return Ok(None);
    }
    let Some(inputs) = client.take_inputs() else {
        return Ok(None);
    };
    let controls = DesktopControls::new(gpu);
    let mouse = client.news();
    let news = mouse.clone();
    let watch = PointerWatch::start(
        gpu,
        controls.last_move(),
        move |look| mouse.look(change(look)),
        move |held| news.held(held),
    )?;
    let input = InputThread::start(inputs, controls, input_failed)?;
    Ok(Some((input, watch)))
}

/// The two pipes to the program that started this one, which is the network part.
pub fn pipes() -> io::Result<(File, File)> {
    // It looks every millisecond whether there is room again.
    wait_precisely();
    let input = io::stdin().as_handle().try_clone_to_owned()?;
    let output = io::stdout().as_handle().try_clone_to_owned()?;
    Ok((input.into(), output.into()))
}

fn guard_command(options: &[&str]) -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg("guard").args(options);
    Ok(command)
}

fn capture(screen: &str, options: &Options, stopped: &Receiver<()>) -> Result<(), Box<dyn Error>> {
    let gpu = Gpu::of_screen(screen)?;
    let sink = match &options.output {
        Some(path) => {
            let config = EncoderConfig {
                mode: options.mode,
                bits_per_second: options.bits_per_second,
            };
            let encoder = CardEncoder::new(&gpu, config)?;
            say(&format!("encoding with {}", encoder.name()));
            Some((encoder, Recording::create(path)?))
        }
        None => None,
    };
    let picture = if options.test_picture {
        Some(TestPicture::show(screen, false)?)
    } else {
        None
    };
    let capture = ScreenCapture::start(&gpu)?;
    let system = System {
        now,
        memory: || Memory {
            normal_kb: normal_memory_kb(),
            graphics_mib: graphics_memory_mib(),
        },
    };
    record(capture, sink, options, stopped, system)?;
    if let Some(picture) = picture {
        say(&format!("test pictures drawn: {}", picture.drawn()));
        picture.finish()?;
    }
    Ok(())
}

/// Windows says this if the user does not allow something: `ERROR_CANCELLED`.
const NOT_ALLOWED: i32 = 1223;

/// Runs this program with other options, and waits until its window is closed. The keys of an
/// installed host need an administrator, for whom Windows asks. "About" needs no keys.
pub fn open_window(options: &[std::ffi::OsString]) -> Result<(), Box<dyn Error>> {
    let needs_keys = options.first().is_none_or(|command| command != "about");
    if needs_keys && installed::is_this() && !is_administrator() {
        let options: Vec<_> = options
            .iter()
            .map(|word| word.to_string_lossy().into_owned())
            .collect();
        return match installed::as_administrator(&options) {
            Err(e) if e.raw_os_error() == Some(NOT_ALLOWED) => Ok(()),
            Ok(0) => Ok(()),
            Ok(_) => Err(crate::icon::no_window(&options[0]).into()),
            Err(e) => Err(e.into()),
        };
    }
    let mut command = Command::new(std::env::current_exe()?);
    command.args(options).stdin(Stdio::null());
    command.stdout(Stdio::null()).stderr(Stdio::null());
    tray::keep_apart(&mut command);
    let end = command.spawn()?.wait()?;
    end.success()
        .then_some(())
        .ok_or(crate::icon::no_window(&options[0]).into())
}

/// The program was started without a terminal of its own, or only got one from Windows.
pub fn prepare_window() {
    tray::leave_terminal();
}

/// Copies this text.
pub fn copy(window: &winit::window::Window, text: &str) -> Result<(), Box<dyn Error>> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle()?.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(flow_platform_windows::clipboard::copy(
            handle.hwnd.get(),
            text,
        )?),
        _ => Err("this is not a window of Windows".into()),
    }
}

/// Gives a window the icon of this program.
pub fn known_window(about: winit::window::WindowAttributes) -> winit::window::WindowAttributes {
    let picture = flow_core::logo::icon(32, false);
    about.with_window_icon(winit::window::Icon::from_rgba(picture, 32, 32).ok())
}

/// The graphics cards, and how they encode.
pub fn graphics() -> String {
    let cards = gpu::cards().into_iter().map(|(maker, name)| {
        let how = if maker == Maker::Amd { "AMF" } else { "NVENC" };
        format!("{name}, encodes with {how}")
    });
    let cards: Vec<_> = cards.collect();
    match cards.is_empty() {
        true => "No card from NVIDIA or AMD, which the host needs".into(),
        false => cards.join("; "),
    }
}
