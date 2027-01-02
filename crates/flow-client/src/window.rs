//! The connection and the window.

use std::{
    error::Error,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU32, AtomicU64, Ordering},
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use flow_core::{
    clipboard::{Sharing, TooLong},
    connection::{self, Datagrams, Offer},
    display::DisplayMode,
    identity::Identity,
    input::{self, Hands},
    sound::Player,
    view::{Event, Trouble, Wishes, view},
};
use flow_decode::{Bar, Method, Pane, Tone, Tool, Wish};
use flow_proto::{
    clipboard::Copied,
    control::{Capability, Cover, Mode, Pointer, Special},
};
use tokio::{runtime::Runtime, sync::oneshot, task::AbortHandle, time};
use winit::{
    application::ApplicationHandler,
    dpi::PhysicalSize,
    event::{DeviceEvent, DeviceId, ElementState, KeyEvent, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
    monitor::MonitorHandle,
    window::{Fullscreen, Window, WindowId},
};

use crate::{
    Options, about,
    board::Board,
    control::Control,
    identity,
    key_test::KeyTest,
    light,
    load::Load,
    machines::Machines,
    meter::Meter,
    same_key, say,
    settings::{self, HandOver, TitleBar},
    settings_window::Opened,
    show::{Arrived, MOST, Pace, Shared, Size, show},
    size::{self, Choice, Keep, Line, Sizes},
    special::{Specials, Way},
    start,
    system::{self, Clipboard, Rules, Speaker, now},
    toolbar::{Press, Status, Toolbar},
};

/// The desktop says which screen a window is on once it is visible. It may never be, so
/// after this long, any screen will do.
const FIND_SCREEN: Duration = Duration::from_secs(1);
const LOOK_AGAIN: Duration = Duration::from_millis(10);
const NAME: &str = "Remote Client";
const FULLSCREEN_KEYS: &[&str] = &["Ctrl", "Alt", "Shift", "F"];
const GAME_KEYS: &[&str] = &["Ctrl", "Alt", "Shift", "M"];
const TOOLBAR_KEYS: &[&str] = &["Ctrl", "Alt", "Shift", "T"];
/// Windows+L, as numbers on Linux. Windows never lets a program catch it.
const LOCK: &[u16] = &[125, 38];
const RELEASE_KEYS: &[&str] = &["Ctrl", "Alt", "Shift", "Z"];

/// What the connection tells the window.
enum News {
    /// The user or `--seconds` wants it.
    Wanted,
    /// The window stays and says why.
    Lost(String),
    /// Nothing can be shown any more.
    Blind(String),
    /// The host takes input, and its picture has this size. It can do this on request.
    Hands(Hands, (u32, u32), Specials),
    /// The host can change the size of its screen, and was asked for this one.
    Sizes(DisplayMode),
    /// The host's picture has this size from now on.
    Shows((u32, u32)),
    /// The host's pointer looks different now.
    Pointer(Option<Pointer>),
    /// Whether a program on the host holds the mouse.
    Held(bool),
    /// The host's sound is played here from now on.
    Sound,
}

/// Opens the window, and connects to the host with this address and key.
pub fn open((address, key): (SocketAddr, HostKey), args: Options) -> Result<(), Box<dyn Error>> {
    let method = args.decoder.as_deref().map(str::parse::<Method>);
    let method = method.transpose()?;
    let folder = args.keys.clone().folder()?;
    system::create_private_folder(&folder)?;
    let name = address.ip().to_string();
    // Until this program ends, nobody makes a new key.
    let _session = same_key(&folder);
    let host = Some((address, key, identity(args.keys)?));
    system::prepare();
    let runtime = Runtime::new()?;

    let events = EventLoop::<News>::with_user_event().build()?;
    let quit = events.create_proxy();
    ctrlc::set_handler(move || drop(quit.send_event(News::Wanted)))?;
    if let Some(seconds) = args.seconds {
        let quit = events.create_proxy();
        runtime.spawn(async move {
            time::sleep(Duration::from_secs(seconds)).await;
            let _ = quit.send_event(News::Wanted);
        });
    }
    let machines = Machines::new(&folder);
    let mut known = machines.all().unwrap_or_default().into_iter();
    let known = known.find(|machine| machine.key == key);
    let listed = known.is_some();
    // What was asked for in the terminal comes first. A measurement stays as it began.
    let wants = known.filter(|_| args.key_test.is_none());
    let wants = wants.map(|machine| machine.wants).unwrap_or_default();
    let wishes = Arc::new(Wishes::default());
    wishes.limit(wants.bits());
    let choice = match (args.mode, args.key_test) {
        (Some(mode), _) => Choice::Given(mode),
        (None, Some(_)) => Choice::Monitor,
        (None, None) => wants.size.unwrap_or_else(|| size::usual(&folder)),
    };
    let place = folder.clone();
    let keep: Keep = Box::new(move |choice| {
        if listed {
            machines.prefer(key, |wants| wants.size = Some(choice))?;
            return Ok(());
        }
        size::keep_usual(&place, choice)
    });
    let mut app = App {
        folder: folder.clone(),
        settings: Opened::default(),
        light: false,
        sizes: Sizes::new(choice, keep),
        wishes,
        specials: Specials::default(),
        monitor: None,
        on: None,
        machine: (listed && args.key_test.is_none()).then_some(key),
        connected: true,
        host,
        from_list: args.from_list,
        title: format!("{NAME} - {address}"),
        mode: args.mode,
        fullscreen: args.fullscreen || wants.full_screen,
        wish: match (method, wants.decoder) {
            (Some(method), _) => Wish::Must(method),
            (None, Some(method)) => Wish::Rather(method),
            (None, None) => Wish::Automatic,
        },
        quit: events.create_proxy(),
        runtime,
        size: Arc::default(),
        board: Arc::default(),
        meter: Arc::new(Meter::new(name)),
        link: Arc::default(),
        task: None,
        key_test: args.key_test.map(|presses| Arc::new(KeyTest::new(presses))),
        // Nothing may cover the picture during a measurement.
        toolbar: args
            .key_test
            .is_none()
            .then(|| Toolbar::new(Some(folder.join("toolbar")))),
        drawn: None,
        sound: (system::SOUND && !args.no_sound && !wants.sound_there).then(Arc::default),
        // A measurement needs no clipboard.
        sharing: (args.key_test.is_none() && !args.no_clipboard)
            .then(|| Arc::new(Sharing::new(!wants.own_clipboard))),
        control: None,
        window: None,
        opened: Instant::now(),
        screen: None,
        keys: ModifiersState::empty(),
        frames: None,
        player: None,
        end: None,
    };
    if let Some(seconds) = args.log {
        let (meter, sound) = (app.meter.clone(), app.sound.clone());
        meter.start_log();
        app.runtime.spawn(async move {
            let mut turns = time::interval(Duration::from_secs(seconds));
            // The first one comes at once.
            turns.tick().await;
            let start = Instant::now();
            loop {
                turns.tick().await;
                let passed = start.elapsed().as_secs();
                if let Some(line) = meter.log() {
                    say(&format!("after {passed} s: {line}"));
                }
                if let Some(player) = sound.as_ref().and_then(|sound| sound.get()) {
                    say(&format!("after {passed} s: {}", player.report()));
                }
            }
        });
    }
    events.run_app(&mut app)?;
    // It may decode in another way than at the start.
    about::remember(&app.folder, &app.meter);
    app.settings.close();

    // The host puts its screens back at once if we say goodbye.
    if let Some(datagrams) = app.link.get() {
        datagrams.close();
        app.runtime
            .block_on(async { time::sleep(Duration::from_millis(100)).await });
    }
    // Gives the desktop its shortcuts back while the window still exists.
    drop(app.control);
    // The player ends when nothing can send it frames any more. It still uses the window.
    drop(app.frames);
    app.runtime.shutdown_timeout(Duration::from_secs(1));
    if let Some(player) = app.player
        && player.join().is_err()
    {
        return Err("the part that shows video crashed".into());
    }
    app.end.map_or(Ok(()), |why| Err(why.into()))
}

type HostKey = flow_core::identity::Fingerprint;

struct App {
    /// The settings.
    folder: PathBuf,
    /// The window for them.
    settings: Opened,
    /// Whether the desktop was light when this began.
    light: bool,
    sizes: Sizes,
    wishes: Arc<Wishes>,
    specials: Specials,
    /// The size of the monitor that the window is on, as far as it is known.
    monitor: Option<DisplayMode>,
    /// The monitor that the window was on the last time.
    on: Option<MonitorHandle>,
    /// Taken when the connection starts.
    host: Option<(SocketAddr, HostKey, Identity)>,
    /// The host, if it is on the list and has settings there that count.
    machine: Option<HostKey>,
    /// There is a connection, or there will be one soon.
    connected: bool,
    /// The window with the machines comes back when this one is gone.
    from_list: bool,
    title: String,
    /// What the user asked for, if anything.
    mode: Option<DisplayMode>,
    fullscreen: bool,
    wish: Wish,
    quit: EventLoopProxy<News>,
    runtime: Runtime,
    size: Arc<Size>,
    board: Arc<Board>,
    meter: Arc<Meter>,
    /// The connection, to say goodbye.
    link: Arc<OnceLock<Datagrams>>,
    /// Makes the connection and receives.
    task: Option<AbortHandle>,
    key_test: Option<Arc<KeyTest>>,
    toolbar: Option<Toolbar>,
    /// The toolbar as it was given to the board the last time.
    drawn: Option<Bar>,
    /// `None` if this client plays no sound.
    sound: Option<Sound>,
    /// `None` if copied text is not shared, whatever the settings say.
    sharing: Option<Arc<Sharing>>,
    /// Uses the window, so it goes first.
    control: Option<Control>,
    window: Option<Arc<Window>>,
    opened: Instant,
    /// Waits for the size that the host's screen should have.
    screen: Option<oneshot::Sender<(DisplayMode, Choice)>>,
    keys: ModifiersState,
    /// Keeps the player going when the connection has ended.
    frames: Option<SyncSender<Arrived>>,
    player: Option<JoinHandle<()>>,
    /// Why this did not go as the user wanted.
    end: Option<String>,
}

impl App {
    /// Opens the window first, so that it can say what goes on from then on.
    fn start(&mut self, events: &ActiveEventLoop) -> Result<(), Box<dyn Error>> {
        if self.window.is_some() {
            return Ok(());
        }
        let size = self
            .mode
            .map_or((1280, 720), |mode| (mode.width(), mode.height()));
        let about = Window::default_attributes()
            .with_title(&self.title)
            .with_inner_size(PhysicalSize::new(size.0, size.1))
            .with_decorations(settings::title_bar(&self.folder) != TitleBar::Never)
            .with_fullscreen(self.fullscreen.then_some(Fullscreen::Borderless(None)));
        let window = Arc::new(events.create_window(system::known_window(about))?);
        self.light = light::dress(&window, &self.folder);
        self.size.set(window.inner_size().into());
        self.size.set_scale(window.scale_factor());
        let pane = Pane::new(window.clone())?;
        self.control = Some(Control::new(&window));
        self.focus_clipboard(window.has_focus());
        self.window = Some(window);
        self.read_settings();
        self.opened = Instant::now();
        let board = self.board.clone();
        if self.toolbar.as_ref().is_some_and(Toolbar::is_hidden) {
            self.explain_toolbar();
        }
        self.refresh_toolbar();

        let (frames, waiting) = sync_channel(MOST);
        self.frames = Some(frames.clone());
        let wishes = self.wishes.clone();
        let load = Arc::new(Load::default());
        let pace = Arc::new(Pace::default());
        let (ready, started) = oneshot::channel();
        let (size, wish) = (self.size.clone(), self.wish);
        let (quit, unusable) = (self.quit.clone(), wishes.clone());
        let player = thread::Builder::new().name("player".into());
        self.player = Some(player.spawn({
            let (board, pace, load) = (board.clone(), pace.clone(), load.clone());
            let (meter, key_test) = (self.meter.clone(), self.key_test.clone());
            move || {
                let shared = Shared {
                    size: &size,
                    wishes: &unusable,
                    board: &board,
                    pace: &pace,
                    meter: &meter,
                    load: &load,
                    key_test: key_test.as_deref(),
                };
                let result = show(pane, wish, ready, waiting, &shared);
                if let Err(e) = result {
                    let _ = quit.send_event(News::Blind(format!("showing the video: {e}")));
                }
            }
        })?);

        let Some((address, key, own)) = self.host.take() else {
            return Ok(());
        };
        board.waiting("Connecting", &format!("Looking for {address}"), now());
        let (screen, wanted) = oneshot::channel();
        self.screen = Some(screen);
        let (quit, link) = (self.quit.clone(), self.link.clone());
        let (explain, measures) = (self.fullscreen, self.key_test.is_some());
        let (meter, sound) = (self.meter.clone(), self.sound.clone());
        let sharing = self.sharing.clone();
        let known = meter.clone();
        let (window, from_list) = (self.size.clone(), self.from_list);
        let (machine, machines) = (self.machine, Machines::new(&self.folder));
        let folder = self.folder.clone();
        let task = self.runtime.spawn(async move {
            // Frames that come before the decoder is open would only be thrown away.
            let (Ok(()), Ok((usual, choice))) = (started.await, wanted.await) else {
                return;
            };
            about::remember(&folder, &known);
            let mut offer = vec![Capability::HEVC, Capability::INPUT];
            offer.extend(sound.is_some().then_some(Capability::SOUND));
            offer.extend(sharing.is_some().then_some(Capability::CLIPBOARD));
            let offer = Offer::new(offer);
            let session = match connection::connect(address, key, &own, &offer).await {
                Ok(session) => session,
                Err(e) => {
                    if from_list && matches!(e, connection::Error::WrongHost(_)) {
                        start::tell(&start::News::OtherKey);
                    }
                    let _ = quit.send_event(News::Lost(reason(e)));
                    return;
                }
            };
            say(&format!("connected to {address}"));
            if let Some(key) = machine {
                // Only the settings show it.
                let can = session.peer.capabilities.contains(&Capability::LIMIT);
                let _ = machines.speaks(key, session.peer.version, can);
            }
            if from_list {
                start::tell(&start::News::Connected);
            }
            let _ = link.set(session.datagrams.clone());
            // The window has found its place by now.
            let resizes = session.peer.capabilities.contains(&Capability::RESIZE);
            let chosen = choice.mode(window.get(), usual).filter(|_| resizes);
            let wanted = chosen.unwrap_or(usual);
            if resizes {
                let _ = quit.send_event(News::Sizes(wanted));
            }
            let next = (
                "Preparing the screen",
                format!("Connected. The host makes a screen with {wanted} Hz"),
            );
            board.waiting(next.0, &next.1, now());
            let mode = to_mode(wanted);
            let takes_input = session.peer.capabilities.contains(&Capability::INPUT);
            if takes_input {
                let (hands, outbox) = Hands::new();
                let size = (wanted.width(), wanted.height());
                let specials = Specials::new(&session.peer.capabilities);
                let _ = quit.send_event(News::Hands(hands, size, specials));
                let datagrams = session.datagrams.clone();
                tokio::spawn(async move {
                    // It ends with the connection, and `view` says why that ended.
                    let _ = input::send(datagrams, outbox).await;
                });
            }
            if measures && !takes_input {
                let why = "the host does not take keys, so there is nothing to measure";
                let _ = quit.send_event(News::Blind(why.into()));
                return;
            }
            let sends_sound = session.peer.capabilities.contains(&Capability::SOUND);
            let sound = sound.filter(|_| sends_sound);
            let started = sound.and_then(|sound| start_sound(&sound).inspect_err(no_sound).ok());
            let (player, speaker) = started.unzip();
            if player.is_some() {
                let _ = quit.send_event(News::Sound);
            }
            let can_copy = session.peer.capabilities.contains(&Capability::CLIPBOARD);
            let sharing = sharing.filter(|_| can_copy);
            // Until the end of the session.
            let _clipboard = sharing.and_then(|sharing| {
                let clipboard = start_clipboard(&sharing, &board, &session.datagrams);
                clipboard.inspect_err(no_clipboard).ok()
            });
            let mut receiver = Receiver {
                frames,
                pace,
                meter,
                load,
                skipping: false,
                next,
                trouble: None,
                cover: None,
                pictures: false,
                explain,
                takes_input,
            };
            let end = view(session, mode, now, &wishes, |event| match event {
                Event::System(system) if from_list => {
                    start::tell(&start::News::System(system));
                }
                Event::Pointer(pointer) => {
                    let _ = quit.send_event(News::Pointer(pointer));
                }
                Event::Held(held) => {
                    say(if held {
                        "a program on the host holds the mouse"
                    } else {
                        "the mouse on the host is free"
                    });
                    let _ = quit.send_event(News::Held(held));
                }
                Event::Sound(packet, began) => {
                    if let Some(player) = &player {
                        player.add(&packet, began);
                    }
                }
                event => {
                    if let Event::Started { mode, .. } = &event {
                        let size = (mode.width.into(), mode.height.into());
                        let _ = quit.send_event(News::Shows(size));
                    }
                    receiver.receive(event, &wishes, &board);
                }
            });
            let end = end.await;
            if let Some(player) = &player {
                say(&format!("sound: {}", player.report()));
            }
            if let Some(speaker) = &speaker {
                let missed = speaker.missed();
                say(&format!(
                    "sound: {missed} samples not ready for the speakers"
                ));
            }
            let _ = quit.send_event(News::Lost(reason(end)));
        });
        self.task = Some(task.abort_handle());
        Ok(())
    }

    /// The user may have changed something.
    fn read_settings(&mut self) {
        // Without the toolbar, there would be no way at all.
        let way = match self.toolbar {
            Some(_) => settings::hand_over(&self.folder),
            None => HandOver::Click,
        };
        if let Some(control) = &mut self.control {
            control.hand_over(way);
        }
        if let Some(window) = &self.window {
            light::follow(window, &self.folder, self.light);
        }
        if let Some(key) = self.machine {
            let all = Machines::new(&self.folder).all().unwrap_or_default();
            if let Some(machine) = all.iter().find(|machine| machine.key == key) {
                self.wishes.limit(machine.wants.bits());
                if let Some(sharing) = &self.sharing {
                    sharing.switch(!machine.wants.own_clipboard);
                }
            }
        }
    }

    /// Copied text only goes to the host while the window is in use.
    fn focus_clipboard(&self, focused: bool) {
        let result = self.sharing.as_ref().map(|sharing| sharing.focus(focused));
        if self.connected && matches!(result, Some(Err(TooLong))) {
            self.board.stays_here();
        }
    }

    /// Opens the window with the settings. This computer needs its mouse and keyboard then.
    fn open_settings(&mut self) {
        self.release();
        if let Err(e) = self.settings.open(&self.folder) {
            let text = format!("The settings cannot be opened: {e}");
            self.board.say(Tone::Danger, &text, now());
        }
    }

    /// Gives the mouse and keyboard back to this computer. False if it has them already.
    /// The toolbar is there from then on, also if it is hidden: for some users, it is the
    /// only way back to the host.
    fn release(&mut self) -> bool {
        if let Some(toolbar) = &mut self.toolbar {
            toolbar.call();
        }
        self.control.as_mut().is_some_and(Control::give_back)
    }

    /// Says how the host gets the mouse and keyboard again. That can need the toolbar, which
    /// the user may have hidden meanwhile.
    fn explain_hand_over(&mut self) {
        if let Some(toolbar) = &mut self.toolbar {
            toolbar.call();
        }
        if let Some(control) = &self.control {
            self.board.say(Tone::Info, control.explain(), now());
        }
    }

    /// The user does not want this connection any more. The window stays, without video.
    fn disconnect(&mut self) {
        match (self.link.get(), &self.task) {
            // The host puts its screens back at once if we say goodbye.
            (Some(datagrams), _) => datagrams.close(),
            (None, Some(task)) => task.abort(),
            (None, None) => {}
        }
        say("disconnected");
        self.board.over(None);
        self.has_ended();
    }

    /// There is no connection any more.
    fn has_ended(&mut self) {
        self.connected = false;
        self.screen = None;
        self.sizes.end();
        self.specials = Specials::default();
        if let Some(control) = &mut self.control {
            control.end();
        }
        if let Some(toolbar) = &mut self.toolbar {
            toolbar.call();
        }
        if let Some(window) = &self.window {
            window.set_title(NAME);
        }
    }

    /// Tells the connection which size to ask for, as soon as that is known.
    fn find_screen(&mut self, events: &ActiveEventLoop) {
        let Some(window) = self.window.as_ref().filter(|_| self.screen.is_some()) else {
            return events.set_control_flow(ControlFlow::Wait);
        };
        let late = self.opened.elapsed() >= FIND_SCREEN;
        let found = self
            .mode
            .or_else(|| window.current_monitor().and_then(monitor_mode));
        let found = found.or_else(|| {
            let any = || window.available_monitors().find_map(monitor_mode);
            late.then(any).flatten()
        });
        let usual = || DisplayMode::new(1920, 1080, 60).ok().filter(|_| late);
        match found.or_else(usual) {
            Some(mode) => {
                if let Some(screen) = self.screen.take() {
                    let _ = screen.send((mode, self.sizes.choice()));
                }
                events.set_control_flow(ControlFlow::Wait);
            }
            None => events.set_control_flow(ControlFlow::WaitUntil(Instant::now() + LOOK_AGAIN)),
        }
    }

    /// The monitor that the window is on now.
    fn monitor(&mut self) -> DisplayMode {
        let now = self.window.as_ref().and_then(|w| w.current_monitor());
        self.monitor = now.and_then(monitor_mode).or(self.monitor);
        let usual = || DisplayMode::new(1920, 1080, 60).expect("it is within the limits");
        self.monitor.unwrap_or_else(usual)
    }

    /// Not every desktop says so when a window goes to another monitor.
    fn look_at_monitor(&mut self) {
        let now = self.window.as_ref().and_then(|w| w.current_monitor());
        if now.is_some() && now != self.on {
            self.on = now;
            self.sizes.window_changed(crate::system::now());
        }
    }

    /// Asks the host for the size that its screen should have now.
    fn follow_size(&mut self) {
        if self.sizes.due().is_none_or(|due| now() < due) {
            return;
        }
        let (window, monitor) = (self.size.get(), self.monitor());
        if let Some(mode) = self.sizes.next(window, monitor, now()) {
            say(&format!("asking the host for {mode}"));
            self.wishes.resize(to_mode(mode));
        }
    }

    /// The size of the window, for the toolbar.
    fn room(&self) -> ((u32, u32), f32) {
        (self.size.get(), self.size.scale())
    }

    /// The player, if the host sends sound and it is played here.
    fn sound(&self) -> Option<&Arc<Player>> {
        self.sound.as_ref().filter(|_| self.connected)?.get()
    }

    /// Tells the toolbar what has changed.
    fn refresh_toolbar(&mut self) {
        let monitor = self.monitor();
        let menu = self.sizes.menu(self.size.get(), monitor);
        let menu: Vec<_> = menu.into_iter().map(|(_, item)| item).collect();
        let keys = self.specials.menu();
        let keys: Vec<_> = keys.into_iter().map(|(.., item)| item).collect();
        let mut status = Status {
            free: true,
            ..Status::default()
        };
        let mut add = |tool, on| status.tools.push((tool, on));
        let mut free = true;
        let mut locked = false;
        if let Some(control) = &self.control {
            (free, locked) = (control.is_free(), control.is_locked());
            if control.has_host() {
                add(Tool::Release, free);
                add(Tool::GameMouse, control.is_game_mouse());
                if !keys.is_empty() {
                    add(Tool::Keys, false);
                }
            }
        }
        if let Some(player) = self.sound() {
            add(Tool::Mute, player.is_muted());
        }
        let full = self.window.as_ref().and_then(|window| window.fullscreen());
        if self.connected {
            add(Tool::Stats, self.meter.size() > 0);
        }
        if !menu.is_empty() {
            add(Tool::Size, false);
        }
        add(Tool::FullScreen, full.is_some());
        let last = if self.connected {
            Tool::Disconnect
        } else if self.from_list {
            Tool::Back
        } else {
            Tool::Quit
        };
        for tool in [Tool::Settings, Tool::Shrink, Tool::Hide, last] {
            add(tool, false);
        }
        (status.free, status.locked) = (free, locked);
        status.menus = vec![(Tool::Keys, keys), (Tool::Size, menu)];
        let room = self.room();
        if let Some(toolbar) = &mut self.toolbar {
            toolbar.update(status, room);
        }
        self.show_toolbar();
    }

    /// Gives the toolbar to the thread that draws, and the right pointer to the window.
    fn show_toolbar(&mut self) {
        let Some(toolbar) = &self.toolbar else { return };
        let bar = toolbar.bar();
        if let Some(control) = &mut self.control {
            control.on_toolbar(toolbar.cursor());
        }
        if bar != self.drawn {
            self.board.put_bar(bar.clone());
            self.drawn = bar;
        }
    }

    fn on_toolbar(&self) -> bool {
        self.toolbar.as_ref().is_some_and(Toolbar::has_mouse)
    }

    fn explain_toolbar(&self) {
        let text = "shows the toolbar, or hold the mouse at the top edge";
        self.board.say_keys(Tone::Info, TOOLBAR_KEYS, text, now());
    }

    fn hide_toolbar(&mut self, hidden: bool) {
        if let Some(toolbar) = &mut self.toolbar {
            toolbar.hide(hidden);
            if hidden {
                self.explain_toolbar();
            }
        }
    }

    /// Does what a button of the toolbar says.
    fn use_tool(&mut self, tool: Tool, events: &ActiveEventLoop) {
        match tool {
            Tool::Release => match &mut self.control {
                Some(control) if control.is_free() => control.take(),
                _ => self.own_key(KeyCode::KeyZ),
            },
            Tool::GameMouse => {
                if let Some(control) = &mut self.control {
                    control.take();
                }
                self.own_key(KeyCode::KeyM);
            }
            Tool::Mute => {
                if let Some(player) = self.sound() {
                    player.mute(!player.is_muted());
                }
            }
            Tool::Stats => self.meter.switch(),
            Tool::FullScreen => self.switch_fullscreen(),
            Tool::Settings => self.open_settings(),
            Tool::Hide => self.hide_toolbar(true),
            Tool::Disconnect if !self.from_list => self.disconnect(),
            // The window with the machines comes back then, if there was one.
            Tool::Disconnect | Tool::Back | Tool::Quit => events.exit(),
            // The toolbar does these itself.
            Tool::Shrink | Tool::Size | Tool::Keys => {}
        }
    }

    /// The user has chosen this line of the menu with the keys.
    fn pick_keys(&self, line: usize) {
        if let Some((way, told, _)) = self.specials.menu().get(line) {
            self.send(*way, told);
        }
    }

    /// Sends what does not reach the host in the usual way, and tells the user so.
    fn send(&self, way: Way, told: &str) {
        let Some(control) = &self.control else { return };
        // What is held would count too.
        control.release();
        let sent = match way {
            Way::Ask(special) => {
                self.wishes.special(special);
                true
            }
            Way::Press(keys) => control.press(keys),
        };
        if sent {
            say(told);
            self.board.say(Tone::Info, told, now());
        }
    }

    /// The user has chosen this line of the menu with the sizes.
    fn pick_size(&mut self, line: usize) {
        let monitor = self.monitor();
        let menu = self.sizes.menu(self.size.get(), monitor);
        match (menu.get(line), &self.window) {
            (Some((Line::Choose(choice), _)), _) => self.sizes.pick(*choice, now()),
            (Some((Line::Fit(width, height), _)), Some(window)) => {
                system::fit(window, (*width, *height));
            }
            _ => {}
        }
    }

    /// Does what one of our shortcuts says.
    fn own_key(&mut self, key: KeyCode) {
        // The host has seen the other three go down.
        if let Some(control) = &self.control {
            control.release();
        }
        match key {
            KeyCode::KeyF => self.switch_fullscreen(),
            KeyCode::KeyM => {
                let on = self.control.as_mut().and_then(Control::switch_game_mouse);
                if let Some(on) = on {
                    let text = if on {
                        "switches the game mouse off again"
                    } else {
                        "switches the game mouse on again"
                    };
                    self.board.say_keys(Tone::Info, GAME_KEYS, text, now());
                }
            }
            KeyCode::KeyS => self.meter.switch(),
            KeyCode::KeyL => {
                if self.specials.can(Special::Lock) {
                    self.pick_keys(0);
                } else {
                    // An old host, or one that does not know how to lock itself.
                    self.send(Way::Press(LOCK), "Windows+L was sent to the host");
                }
            }
            // In a game, the mouse cannot get to the toolbar before it is given back.
            KeyCode::KeyT if !self.control.as_ref().is_some_and(Control::is_locked) => {
                let hidden = self.toolbar.as_ref().is_some_and(Toolbar::is_hidden);
                self.hide_toolbar(!hidden);
            }
            _ => {
                if self.release() {
                    self.explain_hand_over();
                }
            }
        }
    }

    fn switch_fullscreen(&self) {
        let Some(window) = &self.window else { return };
        if window.fullscreen().is_some() {
            window.set_fullscreen(None);
        } else {
            window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            self.board.explain();
        }
    }
}

impl Board {
    fn explain(&self) {
        self.say_keys(Tone::Info, FULLSCREEN_KEYS, "leaves full screen", now());
    }

    /// For a copied text that is too long.
    fn stays_here(&self) {
        let text = "The copied text is longer than 1 MB, so the host does not get it";
        self.say(Tone::Warning, text, now());
    }
}

fn monitor_mode(monitor: MonitorHandle) -> Option<DisplayMode> {
    screen_mode(monitor.size().into(), monitor.refresh_rate_millihertz())
}

fn to_mode(mode: DisplayMode) -> Mode {
    // The limits of `DisplayMode` are far below these.
    let small = |n: u32| u16::try_from(n).unwrap_or(u16::MAX);
    Mode {
        width: small(mode.width()),
        height: small(mode.height()),
        refresh_hz: small(mode.refresh_hz()),
    }
}

/// The nearest mode that a host can make. `None` if the desktop does not know the size.
fn screen_mode((width, height): (u32, u32), millihertz: Option<u32>) -> Option<DisplayMode> {
    // 59.94 Hz and the like count as the whole number next to them.
    let hz = match millihertz.map_or(60, |rate| (rate + 500) / 1000) {
        // Windows cuts them off instead.
        cut @ (59 | 119 | 143 | 239) => cut + 1,
        hz => hz,
    };
    DisplayMode::new(width & !1, height & !1, hz.clamp(1, 500)).ok()
}

/// Why the connection ended, as a sentence for the user.
fn reason(error: connection::Error) -> String {
    let text = match error {
        // The host has written this for the user.
        connection::Error::Refused(text) => text,
        // The title says already that the connection ended.
        connection::Error::Lost(error) => error.to_string(),
        error => error.to_string(),
    };
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// Set when the host sends sound.
type Sound = Arc<OnceLock<Arc<Player>>>;

/// Plays what the player gets, until the speaker is dropped.
fn start_sound(sound: &Sound) -> Result<(Arc<Player>, Speaker), Box<dyn Error + Send + Sync>> {
    let player = Arc::new(Player::new()?);
    let speaker = Speaker::start(player.clone(), |e| no_sound(&e))?;
    let _ = sound.set(player.clone());
    Ok((player, speaker))
}

/// Everything else works without it.
fn no_sound(error: &impl std::fmt::Display) {
    say(&format!("the sound of the host cannot be played: {error}"));
}

/// Shares copied text with the host, until the result is dropped.
fn start_clipboard(
    sharing: &Arc<Sharing>,
    board: &Arc<Board>,
    datagrams: &Datagrams,
) -> Result<Clipboard, Box<dyn Error>> {
    let (may, ours, here) = (sharing.clone(), sharing.clone(), board.clone());
    let rules = Rules {
        before: true,
        allowed: Box::new(move || may.is_on()),
    };
    let clipboard = system::clipboard(rules, move |copied| {
        if ours.copied(copied) == Err(TooLong) {
            here.stays_here();
        }
    })?;
    let (paste, sharing) = (clipboard.paste(), sharing.clone());
    let (board, datagrams) = (board.clone(), datagrams.clone());
    tokio::spawn(async move {
        let arrived = |copied| match copied {
            Copied::Text(text) if sharing.arrived(&text) => paste(text),
            Copied::TooLong if sharing.is_on() => {
                let text = "A text longer than 1 MB was copied on the host, so it stays there";
                board.say(Tone::Warning, text, now());
            }
            _ => {}
        };
        // It ends with the connection, and `view` says why that ended.
        sharing.run(&datagrams, arrived).await;
        datagrams.close();
    });
    Ok(clipboard)
}

/// Everything else works without it.
pub fn no_clipboard(error: &impl std::fmt::Display) {
    say(&format!("copied text is not shared with the host: {error}"));
}

/// Passes on what comes from the host, without ever waiting.
struct Receiver {
    frames: SyncSender<Arrived>,
    pace: Arc<Pace>,
    meter: Arc<Meter>,
    load: Arc<Load>,
    /// Set after a frame that did not fit, until the next keyframe, because the frames in
    /// between would be decoded wrong.
    skipping: bool,
    /// What we wait for before the first picture: a title and more about it.
    next: (&'static str, String),
    trouble: Option<Trouble>,
    /// What the host can neither show nor control at the moment.
    cover: Option<Cover>,
    /// Whether there was a picture already.
    pictures: bool,
    explain: bool,
    /// The user has to know how to get the mouse and keyboard back.
    takes_input: bool,
}

impl Receiver {
    /// What the user has to know now, with a title. What matters most hides the rest.
    fn card(&self) -> Option<(&'static str, &str)> {
        Some(match (self.trouble, self.cover) {
            (Some(Trouble::Silent), _) => {
                ("The host does not answer", "Waiting for it to come back")
            }
            // The picture stands still, and only somebody at the host can go on.
            (_, Some(Cover::Prompt)) => (
                "Windows asks for permission",
                "Somebody has to answer at that computer. Remote can only do it if it is \
                 installed there",
            ),
            (_, Some(Cover::Locked)) => (
                "That computer is locked",
                "Somebody has to unlock it there. Remote can only do it if it is installed \
                 there",
            ),
            (Some(Trouble::NoPicture), _) => ("The picture is late", "The network may be slow"),
            _ if !self.pictures => (self.next.0, &self.next.1),
            _ => return None,
        })
    }

    fn receive(&mut self, event: Event, wishes: &Wishes, board: &Board) {
        let before = self.card().map(|(title, text)| (title, text.to_owned()));
        self.take(event, wishes, board);
        let after = self.card();
        if after == before.as_ref().map(|(title, text)| (*title, &**text)) {
            return;
        }
        match after {
            Some((title, text)) => {
                say(&format!("{title}. {text}"));
                board.waiting(title, text, now());
            }
            None => board.clear(),
        }
    }

    /// Everything but the card.
    fn take(&mut self, event: Event, wishes: &Wishes, board: &Board) {
        match event {
            Event::Started { codec, mode } => {
                self.meter.started(codec, mode);
                self.load.started(mode.refresh_hz, now());
                let mode = format!("{}x{}@{}", mode.width, mode.height, mode.refresh_hz);
                say(&format!("the host sends {mode}"));
                self.next = (
                    "Waiting for the first picture",
                    format!("The host sends {mode} Hz"),
                );
            }
            // Goes to the window or the speakers.
            Event::Pointer(_) | Event::Held(_) | Event::Sound(..) | Event::System(_) => {}
            Event::Name(name) => self.meter.host_is(&name),
            Event::Numbers(numbers) => self.meter.host_says(&numbers, now()),
            Event::Rate(every) => {
                self.meter.one_of(every);
                let Some((before, after)) = self.load.answered(every, now()) else {
                    return;
                };
                let (tone, text) = if after < before {
                    let text = format!(
                        "This computer cannot keep up: {after} pictures per second instead \
                         of {before}"
                    );
                    (Tone::Warning, text)
                } else {
                    let text = format!("The host sends {after} pictures per second again");
                    (Tone::Success, text)
                };
                say(&text);
                board.say(tone, &text, now());
            }
            Event::Trouble(trouble) => {
                let was = std::mem::replace(&mut self.trouble, trouble);
                let text = match was {
                    Some(Trouble::Silent) => "The connection is back",
                    Some(Trouble::NoPicture) => "The picture is back",
                    None => return,
                };
                if trouble.is_none() && self.pictures && self.card().is_none() {
                    say(text);
                    board.say(Tone::Success, text, now());
                }
            }
            Event::Covered(cover) => {
                let was = std::mem::replace(&mut self.cover, cover);
                // The picture goes on, so this is no card in front of it.
                let input = Some(Cover::Administrator);
                if !self.takes_input || (was == input) == (cover == input) {
                    return;
                }
                let (tone, text) = if cover == input {
                    let text = "The mouse and keyboard do not work now: a program that runs as \
                                administrator is in front. Somebody has to click on another \
                                window at that computer";
                    (Tone::Warning, text)
                } else if cover.is_none() {
                    (Tone::Success, "The mouse and keyboard work again")
                } else {
                    return;
                };
                say(text);
                board.say(tone, text, now());
            }
            Event::Frame { frame, delay } => {
                self.meter.arrived(&frame, delay, now());
                self.load.arrived();
                if self.skipping && !frame.info.keyframe {
                    self.meter.skipped();
                    self.load.late();
                    return;
                }
                if !self.pictures {
                    self.pictures = true;
                    // It is not late any more.
                    self.trouble = self.trouble.filter(|t| *t != Trouble::NoPicture);
                    board.has_video();
                    if self.explain {
                        board.explain();
                    }
                    if self.takes_input {
                        let text = "gives the mouse and keyboard back";
                        board.say_keys(Tone::Info, RELEASE_KEYS, text, now());
                    } else {
                        let text = "You can watch this computer, but not control it";
                        board.say(Tone::Info, text, now());
                    }
                }
                let arrived = Arrived {
                    data: frame.data,
                    keyframe: frame.info.keyframe,
                    at: now(),
                    delay,
                };
                self.skipping = !self.pace.has_room(now());
                if !self.skipping {
                    self.pace.arrived();
                    let sent = self.frames.try_send(arrived);
                    if sent.is_err() {
                        self.pace.taken();
                    }
                    self.skipping = matches!(sent, Err(TrySendError::Full(_)));
                }
                if self.skipping {
                    self.meter.skipped();
                    self.load.late();
                    wishes.damaged();
                }
            }
        }
    }
}

impl ApplicationHandler<News> for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if let Err(e) = self.start(events) {
            self.end = Some(e.to_string());
            events.exit();
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        self.find_screen(events);
        self.look_at_monitor();
        self.follow_size();
        let edge = self.toolbar.as_ref().and_then(Toolbar::due);
        if edge.is_some_and(|due| now() >= due) {
            self.hide_toolbar(false);
            self.refresh_toolbar();
        }
        let edge = self.toolbar.as_ref().and_then(Toolbar::due);
        let Some(due) = edge.into_iter().chain(self.sizes.due()).min() else {
            return;
        };
        let left = due.saturating_sub(now());
        if events.control_flow() == ControlFlow::Wait {
            events.set_control_flow(ControlFlow::WaitUntil(Instant::now() + left));
        }
    }

    fn user_event(&mut self, events: &ActiveEventLoop, news: News) {
        match news {
            // This was on its way when the user disconnected.
            News::Lost(_)
            | News::Hands(..)
            | News::Sizes(_)
            | News::Shows(_)
            | News::Held(_)
            | News::Pointer(_)
            | News::Sound
                if !self.connected => {}
            News::Wanted => events.exit(),
            News::Lost(why) => {
                say(&format!("the connection ended: {why}"));
                let text = format!("{why}\n\nYou can close this window.");
                self.board.over(Some(("The connection ended", &text)));
                self.end = Some(why);
                self.has_ended();
                if self.from_list {
                    events.exit();
                }
            }
            News::Hands(hands, picture, specials) => {
                self.specials = specials;
                let hands = Arc::new(hands);
                if let Some(test) = self.key_test.clone() {
                    let (hands, quit) = (hands.clone(), self.quit.clone());
                    thread::spawn(move || {
                        let _ = quit.send_event(match test.run(&hands) {
                            Ok(()) => News::Wanted,
                            Err(e) => News::Blind(e.to_string()),
                        });
                    });
                }
                if let Some(control) = &mut self.control {
                    control.begin(hands, picture);
                }
            }
            News::Sizes(first) => self.sizes.begin(first, now()),
            News::Shows(size) => {
                if let Some(control) = &mut self.control {
                    control.picture(size);
                }
                if self.sizes.shown(size, now()) {
                    let text = format!("The host's screen is {} x {} now", size.0, size.1);
                    self.board.say(Tone::Success, &text, now());
                }
            }
            News::Held(held) => {
                if let Some(control) = &mut self.control {
                    control.held(held);
                }
            }
            // Only the toolbar has to know.
            News::Sound => {}
            News::Pointer(pointer) => {
                if let Some(control) = &mut self.control {
                    control.pointer(events, pointer);
                }
            }
            News::Blind(why) => {
                self.end = Some(why);
                events.exit();
            }
        }
        self.refresh_toolbar();
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => events.exit(),
            WindowEvent::Resized(size) => {
                self.size.set(size.into());
                self.sizes.window_changed(now());
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.size.set_scale(scale_factor);
            }
            WindowEvent::ModifiersChanged(keys) => self.keys = keys.state(),
            WindowEvent::Focused(focused) => {
                if focused {
                    self.read_settings();
                }
                if let Some(control) = &mut self.control {
                    control.focus(focused);
                }
                self.focus_clipboard(focused);
                let room = self.room();
                if let Some(toolbar) = self.toolbar.as_mut().filter(|_| !focused) {
                    toolbar.lost_focus(room);
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key,
                        state,
                        repeat: false,
                        ..
                    },
                is_synthetic,
                ..
            } => {
                if let Some(key) = shortcut(physical_key, state, self.keys) {
                    self.own_key(key);
                    return self.refresh_toolbar();
                }
                // Keys that were pressed before the window had the keyboard are not ours.
                let old = is_synthetic && state.is_pressed();
                if let Some(control) = self.control.as_ref().filter(|_| !old) {
                    control.key(physical_key, state);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let room = self.room();
                if let Some(toolbar) = &mut self.toolbar {
                    toolbar.moved(position.into(), room, now());
                    self.show_toolbar();
                }
                let on_toolbar = self.on_toolbar();
                if let Some(control) = self.control.as_mut().filter(|_| !on_toolbar) {
                    control.place(position.x, position.y);
                }
                // This comes very often, and nothing else has changed.
                return;
            }
            WindowEvent::CursorLeft { .. } => {
                let room = self.room();
                if let Some(toolbar) = &mut self.toolbar {
                    toolbar.left(room);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let room = self.room();
                let press = self.toolbar.as_mut().map_or(Press::Other, |toolbar| {
                    toolbar.button(button, state.is_pressed(), room, now())
                });
                match press {
                    Press::Use(tool) => self.use_tool(tool, events),
                    Press::Pick(Tool::Keys, line) => self.pick_keys(line),
                    Press::Pick(_, line) => self.pick_size(line),
                    Press::Done => {}
                    Press::Other => {
                        let control = self.control.as_mut();
                        if control.is_some_and(|c| c.button(button, state, now())) {
                            self.explain_hand_over();
                        }
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let on_toolbar = self.on_toolbar();
                if let Some(control) = self.control.as_mut().filter(|_| !on_toolbar) {
                    control.wheel(delta);
                }
            }
            _ => return,
        }
        self.refresh_toolbar();
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let (DeviceEvent::MouseMotion { delta }, Some(control)) = (event, &self.control) {
            control.moved(delta);
        }
    }
}

/// The letter, if this is one of our shortcuts: with Ctrl, Alt and Shift. Letting go never
/// is one. The host may have seen the letter go down before the other keys, and has to hear
/// that it is up.
fn shortcut(key: PhysicalKey, state: ElementState, held: ModifiersState) -> Option<KeyCode> {
    let all = held.control_key() && held.alt_key() && held.shift_key();
    match key {
        PhysicalKey::Code(
            key @ (KeyCode::KeyF
            | KeyCode::KeyL
            | KeyCode::KeyM
            | KeyCode::KeyS
            | KeyCode::KeyT
            | KeyCode::KeyZ),
        ) if all && state.is_pressed() => Some(key),
        _ => None,
    }
}

impl Size {
    pub fn set(&self, (width, height): (u32, u32)) {
        let both = u64::from(width) << 32 | u64::from(height);
        self.both.store(both, Ordering::Relaxed);
    }

    pub fn get(&self) -> (u32, u32) {
        let both = self.both.load(Ordering::Relaxed);
        ((both >> 32) as u32, both as u32)
    }

    fn set_scale(&self, scale: f64) {
        self.scale
            .store((scale as f32).to_bits(), Ordering::Relaxed);
    }

    pub fn scale(&self) -> f32 {
        f32::from_bits(self.scale.load(Ordering::Relaxed))
    }
}

impl Default for Size {
    fn default() -> Self {
        Self {
            both: AtomicU64::new(0),
            scale: AtomicU32::new(1.0_f32.to_bits()),
        }
    }
}

#[cfg(test)]
mod tests {
    use flow_proto::{
        assemble::Frame,
        video::{FrameInfo, Profile},
    };

    use super::*;

    #[test]
    fn letting_go_of_a_letter_always_reaches_the_host() {
        use ElementState::{Pressed, Released};
        let all = ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SHIFT;
        use KeyCode::{KeyF, KeyL, KeyM, KeyS, KeyT, KeyZ};
        for key in [KeyF, KeyL, KeyM, KeyS, KeyT, KeyZ] {
            let code = PhysicalKey::Code(key);
            assert_eq!(shortcut(code, Pressed, all), Some(key));
            assert_eq!(shortcut(code, Released, all), None);
            assert_eq!(shortcut(code, Pressed, ModifiersState::CONTROL), None);
        }
        let other = PhysicalKey::Code(KeyCode::KeyA);
        assert_eq!(shortcut(other, Pressed, all), None);
    }

    #[test]
    fn reasons_are_sentences() {
        let refused = |text: &str| reason(connection::Error::Refused(text.into()));
        assert_eq!(refused("the host stopped"), "The host stopped");
        assert_eq!(refused(""), "");
        assert!(reason(connection::Error::TimedOut).starts_with("The other computer"));
        assert!(reason(connection::Error::Forgotten).starts_with("There was silence"));
    }

    #[test]
    fn the_window_never_stays_black_without_a_word() {
        let (frames, _waiting) = sync_channel(1);
        let (wishes, board) = (Wishes::default(), Board::default());
        let mut receiver = Receiver {
            frames,
            pace: Arc::default(),
            meter: Arc::new(Meter::new(String::new())),
            load: Arc::default(),
            skipping: false,
            next: ("Preparing", String::new()),
            trouble: None,
            cover: None,
            pictures: false,
            explain: false,
            takes_input: false,
        };
        let trouble = |receiver: &mut Receiver, trouble| {
            receiver.receive(Event::Trouble(trouble), &wishes, &board);
            board.notice(now()).card.map(|card| card.title)
        };
        assert!(trouble(&mut receiver, Some(Trouble::Silent)).is_some());
        let text = trouble(&mut receiver, None);
        assert_eq!(text.as_deref(), Some("Preparing"));
        // Once there is a picture, nothing covers it.
        receiver.pictures = true;
        assert!(trouble(&mut receiver, Some(Trouble::Silent)).is_some());
        assert_eq!(trouble(&mut receiver, None), None);
    }

    #[test]
    fn what_covers_the_desktop_is_told_until_it_is_gone() {
        let (frames, _waiting) = sync_channel(1);
        let (wishes, board) = (Wishes::default(), Board::default());
        let mut receiver = Receiver {
            frames,
            pace: Arc::default(),
            meter: Arc::new(Meter::new(String::new())),
            load: Arc::default(),
            skipping: false,
            next: ("Preparing", String::new()),
            trouble: None,
            cover: None,
            pictures: true,
            explain: false,
            takes_input: false,
        };
        let mut after = |event| {
            receiver.receive(event, &wishes, &board);
            board.notice(now()).card.map(|card| card.title)
        };
        let lock = || Event::Covered(Some(Cover::Locked));
        let trouble = |trouble| Event::Trouble(Some(trouble));
        let locked = after(lock());
        assert!(locked.is_some());
        // Of course no picture comes then.
        assert_eq!(after(trouble(Trouble::NoPicture)), locked);
        let silent = after(trouble(Trouble::Silent));
        assert!(silent.is_some() && silent != locked);
        assert_eq!(after(Event::Trouble(None)), locked);
        let prompt = after(Event::Covered(Some(Cover::Prompt)));
        assert!(prompt.is_some() && prompt != locked);
        assert_eq!(after(Event::Covered(None)), None);

        // Whatever ends first, only what is still true is left.
        let late = after(trouble(Trouble::NoPicture));
        assert!(late.is_some() && late != locked);
        assert_eq!(after(lock()), locked);
        assert_eq!(after(Event::Covered(None)), late);
        assert_eq!(after(Event::Trouble(None)), None);
        assert_eq!(after(trouble(Trouble::Silent)), silent);
        assert_eq!(after(lock()), silent);
        assert_eq!(after(Event::Covered(None)), silent);
        assert_eq!(after(Event::Trouble(None)), None);

        // The picture goes on behind this one, so nothing may be in front of it.
        assert_eq!(after(Event::Covered(Some(Cover::Administrator))), None);
        assert_eq!(after(lock()), locked);
        assert_eq!(after(Event::Covered(None)), None);
    }

    #[test]
    fn after_a_frame_that_did_not_fit_only_a_keyframe_is_passed_on() {
        let (frames, waiting) = sync_channel(1);
        let (wishes, board) = (Wishes::default(), Board::default());
        let mut receiver = Receiver {
            frames,
            pace: Arc::default(),
            meter: Arc::new(Meter::new(String::new())),
            load: Arc::default(),
            skipping: false,
            next: Default::default(),
            trouble: None,
            cover: None,
            pictures: false,
            explain: false,
            takes_input: false,
        };
        let mut arrive = |number: u32, keyframe| {
            let info = FrameInfo {
                stream: 1,
                number,
                keyframe,
                profile: Profile::Game,
                captured: 0,
            };
            let frame = Frame {
                info,
                data: vec![number as u8],
                lost_before: 0,
                repaired: false,
            };
            let event = Event::Frame { frame, delay: None };
            receiver.receive(event, &wishes, &board);
        };
        let next = || waiting.try_recv().ok().map(|frame| frame.data[0]);

        arrive(1, true);
        arrive(2, false); // There is no room for this one.
        assert_eq!(next(), Some(1));
        arrive(3, false); // There is room, but this one needs number 2.
        assert_eq!(next(), None);
        arrive(4, true);
        arrive(5, true); // No room for a keyframe either.
        assert_eq!(next(), Some(4));
        arrive(6, false);
        assert_eq!(next(), None);
        arrive(7, true);
        assert_eq!(next(), Some(7));
        arrive(8, false);
        assert_eq!(next(), Some(8));
    }

    #[test]
    fn hosts_are_asked_for_screens_they_can_make() {
        let mode = |size, rate| screen_mode(size, rate).map(|mode| mode.to_string());
        assert_eq!(mode((5120, 1440), Some(119_970)).unwrap(), "5120x1440@120");
        assert_eq!(mode((1366, 767), Some(59_940)).unwrap(), "1366x766@60");
        assert_eq!(mode((1920, 1080), Some(59_000)).unwrap(), "1920x1080@60");
        assert_eq!(mode((1920, 1080), Some(75_000)).unwrap(), "1920x1080@75");
        assert_eq!(mode((1920, 1080), None).unwrap(), "1920x1080@60");
        assert_eq!(mode((0, 0), Some(60_000)), None);
    }
}
