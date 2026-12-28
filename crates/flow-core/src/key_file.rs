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
            let made =
                Identity::generate()
                    .map_err(|e| about(&e))
                    .and_then(|(identity, secret)| {
                        let written = file.write_all(&secret).and_then(|()| file.sync_all());
                        written.map(|()| identity).map_err(|e| about(&e))
                    });
            if made.is_err() {
                // An empty file or half a key would stop every later start.
                let _ = fs::remove_file(path);
            }
            Ok(made?)
        }
        // A program that may not write here is not told that the file is there.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists || path.exists() => {
            check(path).map_err(|e| about(&e))?;
            let secret = fs::read(path).map_err(|e| about(&e))?;
            Ok(Identity::from_secret(&secret).map_err(|e| about(&e))?)
        }
        Err(e) => Err(about(&e).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_that_cannot_be_kept_leaves_no_file() {
        let name = format!("flow-key-file-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let _ = fs::remove_file(&path);
        // Opened for reading only, so that writing the key fails.
        let read_only = |path: &Path| {
            File::create_new(path)?;
            File::open(path)
        };
        assert!(load_or_create(&path, read_only, |_| Ok(())).is_err());
        assert!(!path.exists());

        let new = |path: &Path| File::create_new(path);
        let first = load_or_create(&path, new, |_| Ok(())).unwrap();
        let again = load_or_create(&path, new, |_| Ok(())).unwrap();
        assert_eq!(first.fingerprint(), again.fingerprint());
        let may_not = |_: &Path| Err(io::ErrorKind::PermissionDenied.into());
        let again = load_or_create(&path, may_not, |_| Ok(())).unwrap();
        assert_eq!(first.fingerprint(), again.fingerprint());
        fs::remove_file(&path).unwrap();
        assert!(load_or_create(&path, may_not, |_| Ok(())).is_err());
    }
}
