//! Whether the windows are light or dark: like the desktop, or what the user has picked.

use std::{fs, io, path::Path};

use flow_draw::theme::set_light;
use winit::window::{Theme, Window};

use crate::system;

const FILE: &str = "theme";

/// What the user has picked, if anything.
fn picked(folder: &Path) -> Option<bool> {
    match fs::read_to_string(folder.join(FILE)).ok()?.trim() {
        "light" => Some(true),
        "dark" => Some(false),
        _ => None,
    }
}

/// Gives a new window its theme. Returns whether the desktop is light.
pub fn dress(window: &Window, folder: &Path) -> bool {
    let desktop = system::is_light(window);
    let picked = picked(folder);
    if let Some(light) = picked {
        window.set_theme(Some(theme(light)));
    }
    set_light(picked.unwrap_or(desktop));
    desktop
}

/// The user wants this one. The windows follow the desktop again if that has the same.
pub fn pick(window: &Window, folder: &Path, light: bool, desktop: bool) -> io::Result<()> {
    keep(folder, light, desktop)?;
    window.set_theme((light != desktop).then(|| theme(light)));
    set_light(light);
    Ok(())
}

fn keep(folder: &Path, light: bool, desktop: bool) -> io::Result<()> {
    let file = folder.join(FILE);
    if light != desktop {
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

#[test]
fn the_choice_stays_until_it_is_the_one_of_the_desktop() {
    let folder = std::env::temp_dir().join(format!("remote-theme-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    assert_eq!(picked(&folder), None);
    keep(&folder, true, false).unwrap();
    assert_eq!(picked(&folder), Some(true));
    keep(&folder, false, true).unwrap();
    assert_eq!(picked(&folder), Some(false));
    keep(&folder, true, true).unwrap();
    keep(&folder, true, true).unwrap();
    assert_eq!(picked(&folder), None);
    fs::write(folder.join(FILE), "pink").unwrap();
    assert_eq!(picked(&folder), None);
    fs::remove_dir_all(&folder).unwrap();
}
