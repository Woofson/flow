//! The commands on Windows.

use std::{
    error::Error,
    fs::File,
    io::{self, BufRead, BufReader, Read},
    os::windows::io::AsHandle,
    process::Command,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::Duration,
};

use flow_core::{
    capture::Capture,
    display::{DisplayBackend, VirtualDisplay},
    encode::EncoderConfig,
    input::InputThread,
    link::{Others, ScreenEnd, Show},
    show::{End, stream},
};
use flow_encode::nvidia::{NvencEncoder, Wish, ask_driver};
use flow_platform_windows::{
    awake::Awake,
    capture::ScreenCapture,
    controls::DesktopControls,
    desktop::{self, LockWatch, Watch},
    duplicate::Duplicate,
    gpu::Gpu,
    layout::use_only_virtual,
    manager::{Manager, Question, beat, end_if_it_hangs},
    parts::{Lines, given},
    pointer::PointerWatch,
    service,
    sound::HostSound,
    system::{graphics_memory_mib, normal_memory_kb, wait_precisely},
    test_picture::TestPicture,
    virtual_screen::{VirtualScreenBackend, guard_managed},
};
pub use flow_platform_windows::{
    menu,
    private_files::*,
    system::{host_name, now},
    tray,
};
use flow_proto::control::{Capability, Pointer};

use crate::{
    Command as HostCommand, LinkArgs, ServeArgs, display, input_failed, manage, may_fall_asleep,
    network::Network,
    no_sound,
    record::{Memory, Options, System, record},
    recording::Recording,
    say,
    serve::{self, serve},
};

/// Besides video, and input unless the user does not want that.
pub const CAPABILITIES: &[Capability] = &[Capability::SOUND];

pub fn run(command: HostCommand) -> Result<(), Box<dyn Error>> {
    let command = match command {
        HostCommand::Service(_) => return Ok(service::run(manage::run)?),
        HostCommand::Desktop(args) => return desktop(&args),
        HostCommand::Guard {
            managed: true,
            lock,
        } => return Ok(guard_managed(lock)?),
        HostCommand::Protected(args) => return protected(&args),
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
            serve_with(&args, &backend, None, network.end(), &stopped).map(drop)
        }
        HostCommand::Guard { .. } => Ok(backend.guard()?),
        _ => unreachable!("main handles the other commands"),
    }
}

/// The part of the installed host that runs on the desktop of the user, until the manager
/// wants it to end.
fn desktop(args: &LinkArgs) -> Result<(), Box<dyn Error>> {
    let Lines {
        show,
        orders,
        ask,
        mut life,
    } = Lines::open(&args.link)?;
    // It looks every millisecond whether there is room again.
    wait_precisely();
    let (stop, stopped) = mpsc::channel();
    thread::Builder::new().name("life".into()).spawn(move || {
        // It never says anything. The end comes when the manager wants that, or is gone.
        let _ = life.read(&mut [0]);
        let _ = stop.send(());
    })?;
    let manager = Manager::new(ask);
    manager.show_life()?;
    let guard = || {
        let mut command = guard_command(&["--managed"])?;
        // The same rule as here.
        let options = std::env::args_os().skip_while(|option| option != "--lock");
        command.args(options.take(2));
        Ok(command)
    };
    let backend = VirtualScreenBackend::managed(manager.clone(), guard);
    // What a user who signed out in the middle of a session has left.
    backend.remove_leftovers()?;
    let network = ScreenEnd::new(orders, show, now)?;
    network.ready()?;
    if serve_with(&args.serve, &backend, Some(&manager), &network, &stopped)? {
        manager.ask(Question::Stop)?;
    }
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
    let mut encoder = NvencEncoder::new(&gpu, config)?;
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

/// In the network part: hears from the manager about each protected part, and about the
/// two pipes that lead to it.
pub fn hear_of_others(number: usize, others: Others) -> io::Result<()> {
    let lines = BufReader::new(given(number));
    thread::Builder::new()
        .name("others".into())
        .spawn(move || {
            for line in lines.lines().map_while(Result::ok) {
                let numbers = line.split_once(' ');
                let numbers = numbers.and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)));
                let Some((input, output)) = numbers else {
                    return;
                };
                if others.add(given(input), given(output)).is_err() {
                    return;
                }
            }
        })?;
    Ok(())
}

/// Returns whether the user has stopped the host with the icon. `manager` is the one of the
/// installed host.
fn serve_with(
    args: &ServeArgs,
    backend: &VirtualScreenBackend,
    manager: Option<&Manager>,
    network: &ScreenEnd,
    stopped: &Receiver<()>,
) -> Result<bool, Box<dyn Error>> {
    let mut options = args.options();
    options.beat = beat;
    serve(&options, network, stopped, |client, stop| {
        let _awake = Awake::start().inspect_err(may_fall_asleep);
        // Without the installed host, nobody can unlock it from far away.
        let lock = manager.map(|_| LockWatch::start(args.lock)).transpose()?;
        let mut display = display::create(backend, client.mode)?;
        let sound = sound(args.speakers, client);
        let watch = manager.filter(|_| !args.no_prompts).map(|manager| {
            Watch::start(manager.clone(), |e| {
                say(&format!("the client cannot see what Windows asks: {e}"));
            })
        });
        let result = show(display.name(), &options, client, stop);
        drop(watch);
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
        removed?;
        result
    })
}

/// Without this, it still works, but every frame may take longer to encode.
pub fn avoid_power_saving(say: impl Fn(&str)) {
    match ask_driver(&[Wish::FullSpeed]) {
        Ok(true) => say("told the NVIDIA driver not to save power during a stream"),
        Ok(false) => {}
        Err(e) => say(&format!("the graphics card may save power: {e}")),
    }
}

fn show(
    screen: &str,
    options: &serve::Options,
    client: &mut Show,
    stop: &mut dyn FnMut() -> bool,
) -> Result<End, Box<dyn Error>> {
    let gpu = Gpu::of_screen(screen)?;
    let config = EncoderConfig {
        mode: client.mode,
        bits_per_second: client.bits_per_second(),
    };
    let mut encoder = NvencEncoder::new(&gpu, config)?;
    let picture = if options.test_picture {
        Some(TestPicture::show(screen, options.key_test)?)
    } else {
        None
    };
    let mut capture = ScreenCapture::start(&gpu)?;
    let _control = control(&gpu, options.view_only, client, |look| look)?;
    let end = stream(client, &mut capture, &mut encoder, stop)?;
    say(&format!("captured too late: {}", capture.dropped()));
    if let Some(picture) = picture {
        picture.finish()?;
    }
    Ok(end)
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
    let mouse = client.mouse();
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
            Some((NvencEncoder::new(&gpu, config)?, Recording::create(path)?))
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
