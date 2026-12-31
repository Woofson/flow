//! Remote Flow client: shows the screen of a host in a window.

use std::{
    error::Error,
    fs::File,
    io::{self, BufRead, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Args, Parser, Subcommand};
use flow_core::{
    display::DisplayMode,
    identity::{Fingerprint, Identity},
    key_file::{load_or_create, replace},
    pairing::{Code, pair, tidy_name},
};
use machines::{Machine, Machines, Wants};

mod about;
mod board;
mod control;
mod hold;
mod icons;
mod key_test;
mod keys;
mod light;
#[cfg(target_os = "linux")]
mod linux;
mod load;
mod machines;
mod meter;
mod parts;
mod settings;
mod settings_window;
mod show;
mod size;
mod special;
mod start;
mod toolbar;
mod wants;
mod window;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as system;
#[cfg(windows)]
use windows as system;

#[cfg(not(any(target_os = "linux", windows)))]
compile_error!("Remote Flow clients run on Linux and Windows only");

// Its tests. Only the build uses it.
#[cfg(all(test, target_os = "linux"))]
#[path = "../../licences/list.rs"]
mod list;

#[derive(Parser)]
#[command(
    version = env!("REMOTE_VERSION"),
    name = "remote-client",
    about = "Remote Client: shows the screen of a host",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    /// Without one, a window shows your machines.
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    keys: KeyArgs,
}

#[derive(Subcommand)]
enum Command {
    /// Show the key of this client. The host has to approve it once.
    Key(KeyArgs),
    /// Get to know a host that shows a code. Both remember each other then.
    Pair(PairArgs),
    /// List the hosts that this client has paired with.
    Machines(KeyArgs),
    /// Remember a host without pairing. It has to approve this client with
    /// `remote-host approve`.
    Add(AddArgs),
    /// Forget a host. It still has this client on its own list.
    Forget(ForgetArgs),
    /// Connect to a host and show its screen.
    Connect(ConnectArgs),
    /// Open the window with the settings.
    Settings(SettingsArgs),
    /// Hand out the text from the standard input to everybody who pastes, until something else
    /// is copied.
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    HandOut,
    /// Add the client to the menu of programs, to start it without a terminal.
    AddToMenu,
    /// Remove the client from the menu of programs.
    RemoveFromMenu,
}

#[derive(Args, Clone, Default)]
struct KeyArgs {
    /// Folder with the key, instead of the usual one.
    #[arg(long)]
    settings: Option<PathBuf>,
}

impl KeyArgs {
    /// The folder for settings.
    fn folder(self) -> Result<PathBuf, &'static str> {
        let usual = || system::settings_folder().ok_or("there is no folder for settings");
        self.settings.map_or_else(usual, Ok)
    }
}

#[derive(Args)]
struct SettingsArgs {
    /// Begin with the page of the machine with this key.
    #[arg(long, value_name = "KEY")]
    machine: Option<Fingerprint>,
    #[command(flatten)]
    keys: KeyArgs,
}

#[derive(Args)]
struct PairArgs {
    /// Address of the host, such as 192.168.1.10, and its port if that is not 47600.
    #[arg(value_parser = read_address)]
    host: SocketAddr,
    #[command(flatten)]
    keys: KeyArgs,
}

#[derive(Args)]
struct AddArgs {
    /// What to call it.
    name: String,
    /// Address of the host, such as 192.168.1.10, and its port if that is not 47600.
    #[arg(value_parser = read_address)]
    host: SocketAddr,
    /// The key that `remote-host key` shows on the host.
    key: Fingerprint,
    #[command(flatten)]
    keys: KeyArgs,
}

#[derive(Args)]
struct ForgetArgs {
    /// Name or address of the host.
    host: String,
    #[command(flatten)]
    keys: KeyArgs,
}

fn read_address(text: &str) -> Result<SocketAddr, &'static str> {
    machines::address(text).ok_or("this is not an address, such as 192.168.1.10")
}

#[derive(Args)]
struct ConnectArgs {
    /// Name or address of a host that this client has paired with, or any address with
    /// `--key`.
    host: String,
    /// The key that `remote-host key` shows on the host. Not needed after pairing.
    #[arg(long)]
    key: Option<Fingerprint>,
    #[command(flatten)]
    options: Options,
}

#[derive(Args, Default)]
struct Options {
    /// Size and refresh rate of the screen that the host makes, as WIDTHxHEIGHT@HZ.
    /// Normally the size of the window, or what was chosen in the toolbar, and that of the
    /// screen that the window is on if the host cannot change its size.
    #[arg(long)]
    mode: Option<DisplayMode>,
    /// Start in full screen. Ctrl+Alt+Shift+F switches it on and off.
    #[arg(long)]
    fullscreen: bool,
    /// How to decode: vulkan, vaapi (only on Linux) or software. Normally the best one for the graphics
    /// chip, and software if it cannot decode the video.
    #[arg(long)]
    decoder: Option<String>,
    /// Stop after this many seconds.
    #[arg(long)]
    seconds: Option<u64>,
    /// Print every so many seconds what happened since the last time, for long tests.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    log: Option<u64>,
    /// Press a key so many times by itself, measure how long the picture takes to answer,
    /// and stop. The host has to run with `--test-picture --key-test`.
    #[arg(long, value_name = "PRESSES", value_parser = clap::value_parser!(u32).range(1..=10_000))]
    key_test: Option<u32>,
    /// Do not play the sound of the host. Its own speakers play it then.
    #[arg(long)]
    no_sound: bool,
    /// Started by the window with the machines, which hears how it goes: see `start::News`.
    #[arg(long, hide = true)]
    from_list: bool,
    #[command(flatten)]
    keys: KeyArgs,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let from_list = matches!(&cli.command, Some(Command::Connect(args)) if args.options.from_list);
    let own_window = matches!(&cli.command, None | Some(Command::Settings(_)));
    let result = match cli.command {
        #[cfg(target_os = "linux")]
        Some(Command::HandOut) => hand_out(),
        Some(Command::Key(args)) => identity(args).map(|own| println!("{}", own.fingerprint())),
        Some(Command::Pair(args)) => pair_with(args),
        Some(Command::Machines(args)) => list_machines(args),
        Some(Command::Add(args)) => add(args),
        Some(Command::Forget(args)) => forget(args),
        Some(Command::Connect(args)) => connect(args),
        Some(Command::Settings(args)) => {
            let folder = args.keys.folder().map_err(Into::into);
            folder.and_then(|folder| settings_window::run(folder, args.machine))
        }
        Some(Command::AddToMenu) => add_to_menu(),
        Some(Command::RemoveFromMenu) => remove_from_menu(),
        None => cli.keys.folder().map_err(Into::into).and_then(start::run),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if from_list {
                start::tell(&start::News::Failed(e.to_string()));
            }
            if own_window {
                // It may come from the menu, and then nobody sees a terminal.
                let _ = system::tell(system::menu::CLIENT, &format!("This has stopped: {e}"));
            }
            say(&format!("error: {e}"));
            ExitCode::FAILURE
        }
    }
}

fn connect(args: ConnectArgs) -> Result<(), Box<dyn Error>> {
    let host = match args.key {
        Some(key) => (read_address(&args.host)?, key),
        None => {
            let folder = args.options.keys.clone().folder()?;
            let machine = Machines::new(&folder).find(&args.host)?;
            (machine.address, machine.key)
        }
    };
    window::open(host, args.options)
}

fn add_to_menu() -> Result<(), Box<dyn Error>> {
    let place = system::menu::add(system::menu::CLIENT, &std::env::current_exe()?, &[])?;
    say(&format!(
        "added to the menu of programs: {}",
        place.display()
    ));
    Ok(())
}

fn remove_from_menu() -> Result<(), Box<dyn Error>> {
    if !system::menu::remove(system::menu::CLIENT)? {
        return Err("it was not in the menu of programs".into());
    }
    say("removed from the menu of programs");
    Ok(())
}

fn list_machines(args: KeyArgs) -> Result<(), Box<dyn Error>> {
    for machine in Machines::new(&args.folder()?).all()? {
        println!("{} {} {}", machine.key, machine.address, machine.name);
    }
    Ok(())
}

fn add(args: AddArgs) -> Result<(), Box<dyn Error>> {
    let folder = args.keys.folder()?;
    let own = identity_in(&folder)?.fingerprint();
    let machines = Machines::new(&folder);
    let known = |m: &Machine| m.key == args.key || m.address == args.host;
    if let Some(old) = machines.all()?.iter().find(|m| known(m)) {
        return Err(format!("{} has this key or address already", old.name).into());
    }
    if args.name.is_empty() || args.name != tidy_name(&args.name) {
        return Err("a name is one line of at most 64 letters".into());
    }
    let machine = machines.keep(Machine {
        key: args.key,
        address: args.host,
        name: args.name,
        used: None,
        system: None,
        icon: None,
        wants: Wants::default(),
        limits: None,
        protocol: None,
    })?;
    say(&format!("\"{}\" is one of your machines now", machine.name));
    say(&format!("on that machine: remote-host approve {own}"));
    Ok(())
}

fn forget(args: ForgetArgs) -> Result<(), Box<dyn Error>> {
    let machines = Machines::new(&args.keys.folder()?);
    let machine = machines.find(&args.host)?;
    machines.remove(machine.key)?;
    say(&format!("\"{}\" is forgotten", machine.name));
    Ok(())
}

fn pair_with(args: PairArgs) -> Result<(), Box<dyn Error>> {
    let folder = args.keys.folder()?;
    let machines = Machines::new(&folder);
    // A list that cannot be read would only be noticed when the host knows us.
    machines.all()?;
    let code = ask_for_code()?;
    let name = meet(&folder, args.host, &code)?.name;
    say(&format!("paired with \"{name}\""));
    say(&format!("to see it: remote-client connect \"{name}\""));
    Ok(())
}

/// Pairs with the host at `address`, and remembers it.
fn meet(folder: &Path, address: SocketAddr, code: &Code) -> Result<Machine, Box<dyn Error>> {
    // The key stays the same until the host knows it.
    let _session = same_key(folder);
    let own = identity_in(folder)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let paired = runtime.block_on(pair(address, &own, &system::host_name(), code))?;
    let name = if paired.name.is_empty() {
        address.ip().to_string()
    } else {
        paired.name
    };
    let machine = Machine {
        key: paired.host,
        address,
        name,
        used: None,
        system: None,
        icon: None,
        wants: Wants::default(),
        limits: None,
        protocol: None,
    };
    Machines::new(folder).keep(machine)
}

fn ask_for_code() -> Result<Code, Box<dyn Error>> {
    loop {
        let mut terminal = std::io::stderr();
        write!(terminal, "The code that the host shows: ")?;
        terminal.flush()?;
        let mut line = String::new();
        if std::io::stdin().lock().read_line(&mut line)? == 0 {
            return Err("no code was typed".into());
        }
        match line.parse() {
            Ok(code) => return Ok(code),
            Err(e) => say(&format!("{e}")),
        }
    }
}

/// Reads this client's key, or makes one the first time.
fn identity(args: KeyArgs) -> Result<Identity, Box<dyn Error>> {
    identity_in(&args.folder()?)
}

fn identity_in(folder: &Path) -> Result<Identity, Box<dyn Error>> {
    system::create_private_folder(folder)?;
    load_or_create(
        &folder.join("client.key"),
        system::create_private_file,
        system::check_private,
    )
}

/// Says so on the standard output once the text can be pasted.
#[cfg(target_os = "linux")]
fn hand_out() -> Result<(), Box<dyn Error>> {
    use std::io::Read;

    let mut text = String::new();
    io::stdin().take(1 << 20).read_to_string(&mut text)?;
    let ready = || {
        let mut out = io::stdout();
        let _ = out.write_all(b"\n").and_then(|()| out.flush());
    };
    Ok(system::hand_out(text, ready)?)
}

/// Gives this client another key. The hosts do not know that one.
fn new_identity(folder: &Path) -> Result<Identity, Box<dyn Error>> {
    replace(&folder.join("client.key"), system::create_private_file)
}

/// Every picture of a host has this file locked together with the others, so that the key
/// stays the same meanwhile.
fn sessions(folder: &Path) -> io::Result<File> {
    let mut options = File::options();
    let options = options.write(true).create(true).truncate(false);
    options.open(folder.join("session.lock"))
}

/// Nobody makes a new key until this is dropped. Without it, such as in a folder that can only be
/// read or on some network drives, everything else works all the same.
fn same_key(folder: &Path) -> Option<File> {
    let file = sessions(folder).ok()?;
    file.lock_shared().ok()?;
    Some(file)
}

/// Prints a line. Unlike `println!`, it does not panic when the terminal is gone.
fn say(line: &str) {
    let _ = writeln!(std::io::stderr(), "remote-client: {line}");
}
