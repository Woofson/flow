//! Remote Flow host agent. For now it records a virtual display to a file.

use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use flow_core::display::DisplayMode;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod recording;

#[derive(Parser)]
#[command(version, about = "Remote Flow host agent")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a virtual display and keep it until Ctrl+C.
    Display(DisplayArgs),
    /// Capture a new virtual display, and report the timing.
    Capture {
        #[command(flatten)]
        display: DisplayArgs,
        /// Fill the display with a moving test picture.
        #[arg(long)]
        test_picture: bool,
        /// Encode to this HEVC file, such as test.h265. The times of every frame
        /// go into a file with the same name that ends in .csv.
        #[arg(long)]
        output: Option<std::path::PathBuf>,
        /// Bitrate of the file in Mbit/s.
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..=500))]
        bitrate: u32,
    },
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

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            say(&format!("error: {e}"));
            ExitCode::FAILURE
        }
    }
}

/// Prints a line. Unlike `println!`, it does not panic when the terminal is gone.
fn say(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "flow-host: {line}");
}

#[cfg(target_os = "linux")]
use linux::run;

#[cfg(not(target_os = "linux"))]
fn run(command: Command) -> Result<(), Box<dyn std::error::Error>> {
    let (Command::Display(display) | Command::Capture { display, .. }) = command;
    let DisplayArgs { mode, seconds: _ } = display;
    Err(format!("cannot create a {mode} display: not supported on this system yet").into())
}
