//! Whether the windows are light or dark: like the desktop, or what the user has picked.

use std::{fs, io, path::Path};

use flow_draw::theme::set_light;
use winit::window::{Theme, Window};

use crate::system;

const FILE: &str = "theme";

/// What the user has picked, if anything.
pub fn picked(folder: &Path) -> Option<bool> {
    match fs::read_to_string(folder.join(FILE)).ok()?.trim() {
        "light" => Some(true),
        "dark" => Some(false),
        _ => None,
    }
}

/// Gives a new window its theme. Returns whether the desktop is light.
pub fn dress(window: &Window, folder: &Path) -> bool {
    let desktop = system::is_light(window);
    follow(window, folder, desktop);
    desktop
}

/// The user may have picked another one. Does not ask the desktop, which can take a moment.
pub fn follow(window: &Window, folder: &Path, desktop: bool) {
    let picked = picked(folder);
    window.set_theme(picked.map(theme));
    set_light(picked.unwrap_or(desktop));
}

/// The user wants this one. The windows follow the desktop again if that has the same.
pub fn pick(window: &Window, folder: &Path, light: bool, desktop: bool) -> io::Result<()> {
    let other = (light != desktop).then_some(light);
    choose(window, folder, other, desktop)
}

/// The user wants this one whatever the desktop has, or the one of the desktop.
pub fn choose(
    window: &Window,
    folder: &Path,
    light: Option<bool>,
    desktop: bool,
) -> io::Result<()> {
    keep(folder, light)?;
    window.set_theme(light.map(theme));
    set_light(light.unwrap_or(desktop));
    Ok(())
}

fn keep(folder: &Path, light: Option<bool>) -> io::Result<()> {
    let file = folder.join(FILE);
    if let Some(light) = light {
        return fs::write(file, if light { "light\n" } else { "dark\n" });
    }
    match fs::remove_file(file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn theme(light: bool) -> Theme {
    if light { Theme::Light } else { Theme::Dark }
}

/// Tests that change the theme take turns: it is the same for the whole program.
#[cfg(test)]
pub static TURNS: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn the_choice_is_remembered() {
    let folder = std::env::temp_dir().join(format!("remote-theme-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    assert_eq!(picked(&folder), None);
    keep(&folder, Some(true)).unwrap();
    assert_eq!(picked(&folder), Some(true));
    keep(&folder, Some(false)).unwrap();
    assert_eq!(picked(&folder), Some(false));
    keep(&folder, None).unwrap();
    keep(&folder, None).unwrap();
    assert_eq!(picked(&folder), None);
    fs::write(folder.join(FILE), "pink").unwrap();
    assert_eq!(picked(&folder), None);
    fs::remove_dir_all(&folder).unwrap();
}
