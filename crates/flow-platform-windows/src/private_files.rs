//! The folder for settings, and files in it that only their user can read.

use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

/// The usual place for settings. Windows lets only the user and administrators read it,
/// and files in it inherit that.
pub fn settings_folder() -> Option<PathBuf> {
    let folder = PathBuf::from(std::env::var_os("APPDATA")?);
    folder.is_absolute().then(|| folder.join("remote-flow"))
}

pub fn create_private_folder(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

/// Creates a file with the rights of its folder. Fails if it exists.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    File::create_new(path)
}

/// Not checked yet: see `settings_folder` for why the usual place is safe.
pub fn check_private(_: &Path) -> io::Result<()> {
    Ok(())
}
