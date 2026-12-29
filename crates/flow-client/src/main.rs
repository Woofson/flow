//! Remote Flow client: shows the screen of a host in a window.

use std::{error::Error, net::SocketAddr, path::PathBuf, process::ExitCode};

use clap::{Args, Parser, Subcommand};
use flow_core::{
    display::DisplayMode,
    identity::{Fingerprint, Identity},
    key_file::load_or_create,
};

mod board;
mod control;
mod hold;
mod key_test;
mod keys;
#[cfg(target_os = "linux")]
mod linux;
mod load;
mod meter;
mod show;
mod size;
mod special;
mod toolbar;
mod window;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as system;
#[cfg(windows)]
use windows as system;

#[cfg(not(any(target_os = "linux", windows)))]
compile_error!("Remote Flow clients run on Linux and Windows only");

#[derive(Parser)]
#[command(
    version,
    name = "remote-client",
    about = "Remote Client: shows the screen of a host"
)]
struct Cli {
    /// Without one, the window opens and is not connected to anything.
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Show the key of this client. The host has to approve it once.
    Key(KeyArgs),
    /// Connect to a host and show its screen.
    Connect(ConnectArgs),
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
struct ConnectArgs {
    /// Address and port of the host, such as 192.168.1.10:47600.
    host: SocketAddr,
    /// The key that `remote-host key` shows on the host.
    #[arg(long)]
    key: Fingerprint,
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
    #[command(flatten)]
    keys: KeyArgs,
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Some(Command::Key(args)) => identity(args).map(|own| println!("{}", own.fingerprint())),
        Some(Command::Connect(args)) => window::open(Some((args.host, args.key)), args.options),
        None => window::open(None, Options::default()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            say(&format!("error: {e}"));
            ExitCode::FAILURE
        }
    }
}

/// Reads this client's key, or makes one the first time.
fn identity(args: KeyArgs) -> Result<Identity, Box<dyn Error>> {
    let folder = args.folder()?;
    system::create_private_folder(&folder)?;
    load_or_create(
        &folder.join("client.key"),
        system::create_private_file,
        system::check_private,
    )
}

/// Prints a line. Unlike `println!`, it does not panic when the terminal is gone.
fn say(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "remote-client: {line}");
}
