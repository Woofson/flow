//! Keeps this computer's secret key in a file.

use std::{
    error::Error,
    fmt::Display,
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

use crate::identity::Identity;

/// Reads the key, or makes one the first time. `create` makes a new file that only its
/// user can read and fails if there is one, and `check` fails if others can read it.
pub fn load_or_create(
    path: &Path,
    create: impl Fn(&Path) -> io::Result<File>,
    check: impl Fn(&Path) -> io::Result<()>,
) -> Result<Identity, Box<dyn Error>> {
    let about = |e: &dyn Display| format!("{}: {e}", path.display());
    match create(path) {
        Ok(mut file) => {
            let (identity, secret) = Identity::generate()?;
            if let Err(e) = file.write_all(&secret).and_then(|()| file.sync_all()) {
                // Half a key would only cause a confusing error the next time.
                let _ = fs::remove_file(path);
                return Err(about(&e).into());
            }
            Ok(identity)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            check(path).map_err(|e| about(&e))?;
            let secret = fs::read(path).map_err(|e| about(&e))?;
            Ok(Identity::from_secret(&secret).map_err(|e| about(&e))?)
        }
        Err(e) => Err(about(&e).into()),
    }
}
