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

/// Puts a new key in the place of the one in this file. The old one stays if that fails.
pub fn replace(
    path: &Path,
    create: impl Fn(&Path) -> io::Result<File>,
) -> Result<Identity, Box<dyn Error>> {
    let new = path.with_extension("new");
    // Half of an earlier try is not a key.
    if let Err(e) = fs::remove_file(&new)
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(format!("{}: {e}", new.display()).into());
    }
    let identity = load_or_create(&new, create, |_| Err(io::ErrorKind::AlreadyExists.into()))?;
    if let Err(e) = fs::rename(&new, path) {
        let _ = fs::remove_file(&new);
        return Err(format!("{}: {e}", path.display()).into());
    }
    Ok(identity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_key_takes_the_place_of_the_old_one() {
        let name = format!("flow-new-key-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("client.key");
        let create = |path: &Path| File::create_new(path);
        let read = || load_or_create(&path, create, |_| Ok(())).unwrap();
        let old = read().fingerprint();
        // Left by a program that was stopped.
        fs::write(folder.join("client.new"), "half").unwrap();
        let new = replace(&path, create).unwrap().fingerprint();
        assert_ne!(new, old);
        assert_eq!(read().fingerprint(), new);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        // Without a new one, the old one stays.
        let may_not = |_: &Path| Err(io::ErrorKind::PermissionDenied.into());
        assert!(replace(&path, may_not).is_err());
        assert_eq!(read().fingerprint(), new);
        fs::remove_dir_all(&folder).unwrap();
    }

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
