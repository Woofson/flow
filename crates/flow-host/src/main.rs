//! Remote Flow host agent: streams a virtual display to a client, or records it to a file.

use std::{
    error::Error,
    net::SocketAddr,
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use clap::{Args, Parser, Subcommand};
use flow_core::{display::DisplayMode, identity::Fingerprint, link::NetworkEnd, rights::Rights};
use flow_proto::control::Capability;
use keys::Keys;

mod about_window;
mod clients_window;
mod display;
mod icon;
mod keys;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod manage;
mod network;
mod pair_window;
mod pairing;
mod parts;
mod record;
mod recording;
mod serve;
#[cfg(windows)]
mod setup;
#[cfg(windows)]
mod windows;

#[derive(Parser)]
#[command(
    version = env!("REMOTE_VERSION"),
    name = "remote-host",
    about = "Remote Host: lets other computers use this one"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Wait for approved clients, and stream a new virtual display to them.
    Serve(ServeArgs),
    /// Show the key of this host, which its clients need.
    Key(KeyArgs),
    /// Show a code that lets a new client in. The host has to be running.
    Pair(PairArgs),
    /// Let a client connect from now on, or change its name and what it may do.
    Approve(ApproveArgs),
    /// Do not let a client connect any more. A running session ends.
    Forget(ForgetArgs),
    /// List the approved clients.
    Clients(ClientsArgs),
    /// Create a virtual display and keep it until Ctrl+C.
    Display(DisplayArgs),
    /// Capture a new virtual display, and report the timing.
    Capture(CaptureArgs),
    /// Add the host to the menu of programs, to start it without a terminal. Takes the same
    /// options as `serve`, and starts the host with them.
    AddToMenu(ServeArgs),
    /// Remove the host from the menu of programs.
    RemoveFromMenu,
    /// Let the host make a virtual keyboard, which clients need to control this computer. Needed
    /// once, and asks for the password of the administrator. Every program of whoever is signed
    /// in at this computer may make one then.
    #[cfg(target_os = "linux")]
    AllowKeyboard {
        /// Take it back.
        #[arg(long)]
        remove: bool,
    },
    /// Started by the host itself: restores the screens if the host is killed.
    #[command(hide = true)]
    Guard {
        /// The manager of the installed host switches the display off.
        #[arg(long)]
        managed: bool,
        /// The host shows the main screen as it is.
        #[cfg(windows)]
        #[arg(long)]
        main_screen: bool,
        /// As for the installed host.
        #[cfg(windows)]
        #[arg(long, default_value_t)]
        lock: flow_platform_windows::desktop::Lock,
        /// As for the desktop part.
        #[cfg(windows)]
        #[arg(long)]
        from_afar: bool,
    },
    /// Show the window about this program, with the licences of everything inside it.
    About,
    /// Hand out the text from the standard input to everybody who pastes, until something else
    /// is copied.
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    HandOut,
    /// Started by the host itself: shows its icon.
    #[command(hide = true)]
    Tray(TrayArgs),
    /// Started by the host itself, with the same options: the part that talks to the
    /// network.
    #[command(hide = true)]
    Network(NetworkArgs),
    /// Install the host, so that it starts with Windows. Asks for administrator rights.
    #[cfg(windows)]
    Install(setup::InstallArgs),
    /// Remove the installed host.
    #[cfg(windows)]
    Uninstall(setup::UninstallArgs),
    /// Start the installed host again after it was stopped.
    #[cfg(windows)]
    Start(setup::Tell),
    /// Started by Windows: the manager of the installed host.
    #[cfg(windows)]
    #[command(hide = true)]
    Service(ServeArgs),
    /// Started by the manager: the part with the screen, the sound and the input.
    #[cfg(windows)]
    #[command(hide = true)]
    Desktop(LinkArgs),
    /// Started by the manager for a while: the part for prompts and the lock screen.
    #[cfg(windows)]
    #[command(hide = true)]
    Protected(LinkArgs),
    /// Started by the manager while nobody is signed in.
    #[cfg(windows)]
    #[command(hide = true)]
    SignIn(LinkArgs),
    /// Started by the manager: makes the virtual display the only screen.
    #[cfg(windows)]
    #[command(hide = true)]
    OnlyVirtual {
        mode: flow_core::display::DisplayMode,
    },
}

#[derive(Args)]
struct NetworkArgs {
    /// Started by the manager, which brings the parts with the screen.
    #[cfg(windows)]
    #[arg(long)]
    managed: bool,
    /// The manager can do what Ctrl+Alt+Del does.
    #[cfg(windows)]
    #[arg(long)]
    ctrl_alt_del: bool,
    #[command(flatten)]
    serve: ServeArgs,
}

#[cfg(windows)]
#[derive(Args)]
struct LinkArgs {
    /// The name of the pipes to the other parts.
    #[arg(long)]
    link: String,
    /// The user may have signed in through this host, and not at the computer itself.
    #[arg(long)]
    from_afar: bool,
    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Args)]
struct KeyArgs {
    /// Folder with the key and the list of clients, instead of the usual one.
    #[arg(long)]
    settings: Option<PathBuf>,
}

#[derive(Args)]
struct ApproveArgs {
    /// The key that the client shows, 64 digits and letters.
    client: Fingerprint,
    /// A name for it, such as "laptop".
    name: Option<String>,
    /// What it may do besides watching: `control` for the mouse and keyboard, and `clipboard`,
    /// with a comma between them. `watch` allows nothing else. Normally everything, and for a
    /// client that is on the list already, the same as before.
    #[arg(long)]
    may: Option<Rights>,
    #[command(flatten)]
    keys: KeyArgs,
}

#[derive(Args)]
struct PairArgs {
    /// A name for the client, such as "laptop". Normally the one that it has for itself.
    name: Option<String>,
    /// What it may do besides watching, as for `approve`.
    #[arg(long)]
    may: Option<Rights>,
    /// Started by the icon: shows the code in a window.
    #[arg(long, hide = true, conflicts_with_all = ["name", "may"])]
    window: bool,
    /// Where the host listens, for the address in the window.
    #[arg(long, hide = true, requires = "window")]
    listen: Option<SocketAddr>,
    #[command(flatten)]
    keys: KeyArgs,
}

#[derive(Args)]
struct ClientsArgs {
    /// Started by the icon: shows them in a window, where they can be changed.
    #[arg(long, hide = true)]
    window: bool,
    #[command(flatten)]
    keys: KeyArgs,
}

#[derive(Args)]
struct TrayArgs {
    /// Where the host listens.
    #[arg(long)]
    listen: Option<SocketAddr>,
    #[command(flatten)]
    keys: KeyArgs,
}

#[derive(Args)]
struct ForgetArgs {
    /// The key of the client.
    client: Fingerprint,
    #[command(flatten)]
    keys: KeyArgs,
}

#[derive(Args)]
struct ServeArgs {
    /// Address and port to listen on. As it is, only this computer can connect.
    #[arg(long, default_value = "127.0.0.1:47600")]
    listen: SocketAddr,
    /// The highest video bitrate in Mbit/s. The network can make it lower.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=500))]
    bitrate: u32,
    /// Fill the display with a moving test picture.
    #[arg(long)]
    test_picture: bool,
    /// Let the test picture answer to a key, for clients that measure the delay. On Linux,
    /// it takes the keyboard of this computer while a client is connected.
    #[arg(long, requires = "test_picture", conflicts_with = "view_only")]
    key_test: bool,
    /// Clients can only watch, and not use the mouse and keyboard.
    #[arg(long)]
    view_only: bool,
    /// The speakers of this computer play along. Normally, only the client plays the sound.
    #[arg(long)]
    speakers: bool,
    /// Do not show the icon with the menu to disconnect a client and to stop the host.
    #[arg(long)]
    no_icon: bool,
    /// For the installed host: clients cannot use prompts for permission and the lock screen.
    #[cfg(windows)]
    #[arg(long, hide = true)]
    no_prompts: bool,
    /// For the installed host: whether to lock this computer when a session ends.
    #[cfg(windows)]
    #[arg(long, hide = true, default_value_t)]
    lock: flow_platform_windows::desktop::Lock,
    /// Nobody sees a terminal, so tell the user on the desktop why the host cannot go on.
    #[arg(long, hide = true)]
    from_menu: bool,
    #[command(flatten)]
    keys: KeyArgs,
}

impl ServeArgs {
    fn options(&self) -> serve::Options {
        serve::Options {
            test_picture: self.test_picture,
            key_test: self.key_test,
            icon: !self.no_icon,
            settings: self.keys.settings.clone(),
            listen: self.listen,
            view_only: self.view_only,
            beat: || {},
            hands_over: || false,
        }
    }

    /// `capabilities` are those of this computer.
    fn network(&self, mut capabilities: Vec<Capability>) -> network::Options {
        if self.view_only {
            let hands = [
                Capability::LOCK,
                Capability::CTRL_ALT_DEL,
                Capability::CLIPBOARD,
            ];
            capabilities.retain(|one| !hands.contains(one));
        } else {
            capabilities.push(Capability::INPUT);
        }
        network::Options {
            listen: self.listen,
            max_bits: self.bitrate * 1_000_000,
            capabilities,
            name: system::host_name(),
            system: system::about(),
        }
    }
}

#[derive(Args)]
struct DisplayArgs {
    /// Size and refresh rate, as WIDTHxHEIGHT@HZ.
    #[arg(long, default_value = "1920x1080@120")]
    mode: DisplayMode,
    /// Stop after this many seconds.
    #[arg(long)]
    seconds: Option<u64>,
}

#[derive(Args)]
struct CaptureArgs {
    #[command(flatten)]
    display: DisplayArgs,
    /// Fill the display with a moving test picture.
    #[arg(long)]
    test_picture: bool,
    /// Encode to this HEVC file, such as test.h265. The times of every frame
    /// go into a file with the same name that ends in .csv.
    #[arg(long)]
    output: Option<PathBuf>,
    /// Bitrate of the file in Mbit/s.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..=500))]
    bitrate: u32,
}

impl CaptureArgs {
    fn options(self) -> record::Options {
        record::Options {
            mode: self.display.mode,
            limit: self.display.seconds.map(std::time::Duration::from_secs),
            test_picture: self.test_picture,
            output: self.output,
            bits_per_second: self.bitrate * 1_000_000,
        }
    }
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Key(args) => show_key(args),
        Command::Pair(args) => pair(args),
        Command::Approve(args) => approve(&args),
        Command::Forget(args) => forget(&args),
        Command::Clients(args) => list_clients(args),
        Command::About => {
            system::prepare_window();
            about_window::run()
        }
        #[cfg(target_os = "linux")]
        Command::HandOut => flow_platform_linux::clipboard::hand_out_input().map_err(Into::into),
        Command::AddToMenu(args) => add_to_menu(&args),
        Command::RemoveFromMenu => remove_from_menu(),
        #[cfg(target_os = "linux")]
        Command::AllowKeyboard { remove } => allow_keyboard(!remove),
        Command::Tray(args) => icon::run(args.keys.settings, args.listen),
        Command::Network(args) => run_network(args),
        #[cfg(windows)]
        Command::Install(args) => setup::install(&args),
        #[cfg(windows)]
        Command::Uninstall(args) => setup::uninstall(&args),
        #[cfg(windows)]
        Command::Start(tell) => setup::start(&tell),
        Command::Serve(args) if args.from_menu => run(Command::Serve(args)).inspect_err(|e| {
            let text = format!("The host stopped: {e}");
            if let Err(e) = system::tray::tell(system::menu::HOST, &text) {
                say(&format!("the desktop shows no messages: {e}"));
            }
        }),
        command => run(command),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            say(&format!("error: {e}"));
            ExitCode::FAILURE
        }
    }
}

fn run_network(args: NetworkArgs) -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    let capabilities = system::capabilities(args.managed, args.ctrl_alt_del);
    #[cfg(not(windows))]
    let capabilities = system::capabilities();
    let options = args.serve.network(capabilities);
    let keys = Keys::new(args.serve.keys.settings)?;
    #[cfg(windows)]
    let managed = args.managed.then(system::managed_end).transpose()?;
    #[cfg(not(windows))]
    let managed = None;
    let end = match managed {
        Some(end) => end,
        None => {
            let (input, output) = system::pipes()?;
            NetworkEnd::new(input, output)?
        }
    };
    network::run(&end, &options, &keys, system::now)
}

fn show_key(args: KeyArgs) -> Result<(), Box<dyn Error>> {
    println!("{}", Keys::new(args.settings)?.identity()?.fingerprint());
    Ok(())
}

fn pair(args: PairArgs) -> Result<(), Box<dyn Error>> {
    let keys = Keys::new(args.keys.settings)?;
    if args.window {
        system::prepare_window();
        return pair_window::run(&keys, args.listen);
    }
    if args.name.as_deref().is_some_and(|n| !keys::is_name(n)) {
        return Err(keys::NOT_A_NAME.into());
    }
    let wishes = pairing::Wishes {
        name: args.name,
        rights: args.may,
    };
    let desk = pairing::Desk::open(&keys, system::host_name(), wishes)?;
    let stop = Arc::new(AtomicBool::new(false));
    let wanted = stop.clone();
    ctrlc::set_handler(move || wanted.store(true, Ordering::Relaxed))?;
    println!("The code is {}", desk.code());
    say("type it on the other computer within 2 minutes: remote-client pair ADDRESS");
    say("the host has to be running; Ctrl+C stops this");
    let guest = desk.wait(|| stop.load(Ordering::Relaxed))?;
    say(&format!(
        "paired with \"{}\", which may connect: {}",
        guest.name, guest.rights
    ));
    say(&format!("its key is {}", guest.key));
    Ok(())
}

fn approve(args: &ApproveArgs) -> Result<(), Box<dyn Error>> {
    let keys = Keys::new(args.keys.settings.clone())?;
    let rights = keys.approve(args.client, args.name.as_deref(), args.may)?;
    say(&format!("{} may connect: {rights}", args.client));
    Ok(())
}

fn forget(args: &ForgetArgs) -> Result<(), Box<dyn Error>> {
    if !Keys::new(args.keys.settings.clone())?.forget(args.client)? {
        return Err("this client is not on the list".into());
    }
    say(&format!("{} may not connect any more", args.client));
    Ok(())
}

fn list_clients(args: ClientsArgs) -> Result<(), Box<dyn Error>> {
    let keys = Keys::new(args.keys.settings)?;
    if args.window {
        system::prepare_window();
        return clients_window::run(&keys);
    }
    for client in keys.clients()? {
        println!("{} {} {}", client.key, client.rights, client.name);
    }
    Ok(())
}

fn add_to_menu(args: &ServeArgs) -> Result<(), Box<dyn Error>> {
    if args
        .keys
        .settings
        .as_ref()
        .is_some_and(|f| !f.is_absolute())
    {
        return Err("the folder with the settings has to be a full path here".into());
    }
    // Everything after the name of this command, which clap has checked.
    let options = std::env::args().skip(2);
    let options = ["serve".into(), "--from-menu".into()]
        .into_iter()
        .chain(options);
    let place = system::menu::add(
        system::menu::HOST,
        &std::env::current_exe()?,
        &options.collect::<Vec<_>>(),
    )?;
    say(&format!(
        "added to the menu of programs: {}",
        place.display()
    ));
    if args.listen.ip().is_loopback() {
        say("only this computer can connect; add --listen 0.0.0.0:47600 for others");
    }
    Ok(())
}

fn remove_from_menu() -> Result<(), Box<dyn Error>> {
    if !system::menu::remove(system::menu::HOST)? {
        return Err("it was not in the menu of programs".into());
    }
    say("removed from the menu of programs");
    Ok(())
}

#[cfg(target_os = "linux")]
fn allow_keyboard(allow: bool) -> Result<(), Box<dyn Error>> {
    use flow_platform_linux::keyboard_rule::{is_allowed, set};
    set(allow).map_err(|e| format!("the rule for the virtual keyboard was not changed: {e}"))?;
    say(match (allow, is_allowed()) {
        (true, true) => "the host may make a virtual keyboard now, also after a restart",
        (true, false) => "the rule is there. Restart this computer, so that it counts",
        (false, false) => "the host may not make a virtual keyboard any more",
        (false, true) => {
            "our rule is gone. The host may still make a virtual keyboard, because of another \
             program such as Steam, or until this computer restarts"
        }
    });
    Ok(())
}

/// Prints a line. Unlike `println!`, it does not panic when the terminal is gone.
fn say(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "remote-host: {line}");
}

/// The session ends too then, with the next key.
fn input_failed(error: impl std::fmt::Display) {
    say(&format!("the mouse and keyboard stopped: {error}"));
}

/// The stream works without it.
fn no_sound(error: impl std::fmt::Display) {
    say(&format!("the client hears nothing: {error}"));
}

/// The stream works without it.
fn no_clipboard(error: impl std::fmt::Display) {
    say(&format!("copied text stays where it is: {error}"));
}

/// The stream works without it.
fn may_fall_asleep(error: &impl std::fmt::Display) {
    say(&format!(
        "this computer may lock itself or sleep during the session: {error}"
    ));
}

#[cfg(target_os = "linux")]
use linux::{self as system, run};
#[cfg(windows)]
use windows::{self as system, run};

#[cfg(not(any(target_os = "linux", windows)))]
compile_error!("Remote Flow hosts run on Linux and Windows only");
