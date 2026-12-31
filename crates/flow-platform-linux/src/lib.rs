//! Linux implementations of the platform traits. Empty on other systems.
#![cfg(target_os = "linux")]

pub mod awake;
pub mod capture;
pub mod clipboard;
pub mod controls;
mod grip;
pub mod guard;
pub mod headless;
pub mod hyprland;
pub mod lock;
pub mod main_screen;
pub mod menu;
pub mod pointer;
pub mod private_files;
/// Only for programs with a window.
#[cfg(feature = "window")]
#[allow(unsafe_code, reason = "windows are handed over as pointers")]
pub mod shortcuts;
pub mod sound;
pub mod test_picture;
pub mod theme;
pub mod tray;
mod wayland;

/// The current time on the clock that all frame timestamps use.
pub fn now() -> std::time::Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    std::time::Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// What people call this Linux, with its version if it has one.
pub fn system_name() -> String {
    let text = std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"));
    name_in(&text.unwrap_or_default())
}

fn name_in(about: &str) -> String {
    let value = |key: &str| {
        let mut lines = about.lines();
        let value = lines.find_map(|line| line.strip_prefix(key)?.strip_prefix('='))?;
        let value = value.trim().trim_matches(['"', '\'']);
        (!value.is_empty()).then(|| value.to_owned())
    };
    let name = value("NAME").unwrap_or_else(|| "Linux".into());
    match value("VERSION_ID") {
        Some(version) => format!("{name} {version}"),
        None => name,
    }
}

#[test]
fn every_linux_has_a_name() {
    for (about, name) in [
        (
            "NAME=\"CachyOS Linux\"\nPRETTY_NAME=\"CachyOS\"\n",
            "CachyOS Linux",
        ),
        ("VERSION_ID='13'\nNAME=Debian\n", "Debian 13"),
        ("PRETTY_NAME=\"x\"\nNAME=\nVERSION_ID=\"\"", "Linux"),
        ("", "Linux"),
    ] {
        assert_eq!(name_in(about), name);
    }
}

/// As [`system_name`], with the kernel and the desktop, for a report of a problem.
pub fn system_details() -> String {
    let about = rustix::system::uname();
    let mut text = format!(
        "{}, kernel {}",
        system_name(),
        about.release().to_string_lossy()
    );
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if !desktop.is_empty() {
        text += &format!(", {desktop}");
    }
    text
}

/// The names of the cards from NVIDIA, which the host can use, each one once. Its driver tells
/// them.
pub fn nvidia_cards() -> Vec<String> {
    let cards = std::fs::read_dir("/proc/driver/nvidia/gpus");
    let cards = cards.into_iter().flatten().flatten();
    let texts =
        cards.filter_map(|card| std::fs::read_to_string(card.path().join("information")).ok());
    let mut names: Vec<_> = texts.filter_map(|text| model(&text)).collect();
    names.sort();
    names.dedup();
    names
}

/// From lines such as "Model: \t\t NVIDIA GeForce RTX 5090".
fn model(about: &str) -> Option<String> {
    let name = about.lines().find_map(|line| line.strip_prefix("Model:"))?;
    let name: String = name.trim().chars().filter(|c| !c.is_control()).collect();
    Some(name).filter(|name| !name.is_empty())
}

#[test]
fn the_driver_names_the_card() {
    let text = "IRQ:   16\nModel: \t\t NVIDIA GeForce RTX 5090\nBus Type: \t PCIe\n";
    assert_eq!(model(text).as_deref(), Some("NVIDIA GeForce RTX 5090"));
    assert_eq!(model("Model: \n"), None);
    assert_eq!(model(""), None);
}

/// The name of this computer.
pub fn host_name() -> String {
    let about = rustix::system::uname();
    about.nodename().to_string_lossy().into_owned()
}
