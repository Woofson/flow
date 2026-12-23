//! This computer's key, and the list of clients that may connect.

use std::{
    error::Error,
    fs,
    io::{self, Write},
    path::PathBuf,
};

use flow_core::identity::{Fingerprint, Identity};

use crate::system;

const MAX_NAME: usize = 64;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub struct Keys {
    folder: PathBuf,
}

pub struct Client {
    pub key: Fingerprint,
    pub name: String,
}

impl Keys {
    /// Uses the usual place for settings if there is no `folder`.
    pub fn new(folder: Option<PathBuf>) -> Result<Self> {
        let usual = || system::settings_folder().ok_or("there is no folder for settings");
        let folder = folder.map_or_else(usual, Ok)?;
        system::create_private_folder(&folder)?;
        Ok(Self { folder })
    }

    /// Reads the key, or makes one the first time.
    pub fn identity(&self) -> Result<Identity> {
        let path = self.folder.join("host.key");
        let about = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        match system::create_private_file(&path) {
            Ok(mut file) => {
                let (identity, secret) = Identity::generate()?;
                if let Err(e) = file.write_all(&secret).and_then(|()| file.sync_all()) {
                    // Half a key would only cause a confusing error the next time.
                    let _ = fs::remove_file(&path);
                    return Err(about(&e).into());
                }
                Ok(identity)
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                system::check_private(&path).map_err(|e| about(&e))?;
                let secret = fs::read(&path).map_err(|e| about(&e))?;
                Ok(Identity::from_secret(&secret).map_err(|e| about(&e))?)
            }
            Err(e) => Err(about(&e).into()),
        }
    }

    pub fn clients(&self) -> Result<Vec<Client>> {
        let text = match fs::read_to_string(self.list()) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{}: {e}", self.list().display()).into()),
        };
        let lines = text.lines().enumerate().filter(|(_, l)| !l.is_empty());
        lines
            .map(|(number, line)| {
                let (key, name) = line.split_once(' ').unwrap_or((line, ""));
                let key = key
                    .parse()
                    .map_err(|e| format!("{}, line {}: {e}", self.list().display(), number + 1))?;
                Ok(Client {
                    key,
                    name: name.to_owned(),
                })
            })
            .collect()
    }

    /// Lets a client connect from now on. A client that is on the list gets a new name.
    pub fn approve(&self, key: Fingerprint, name: &str) -> Result<()> {
        if name.len() > MAX_NAME || name.chars().any(char::is_control) {
            return Err(format!("a name is one line of at most {MAX_NAME} letters").into());
        }
        let mut clients = self.clients()?;
        clients.retain(|c| c.key != key);
        clients.push(Client {
            key,
            name: name.to_owned(),
        });
        self.save(&clients)
    }

    /// Returns false if the client was not on the list.
    pub fn forget(&self, key: Fingerprint) -> Result<bool> {
        let mut clients = self.clients()?;
        let before = clients.len();
        clients.retain(|c| c.key != key);
        let found = clients.len() < before;
        if found {
            self.save(&clients)?;
        }
        Ok(found)
    }

    fn save(&self, clients: &[Client]) -> Result<()> {
        let lines = clients.iter().map(|c| format!("{} {}\n", c.key, c.name));
        let new = self.folder.join("clients.new");
        // A host that reads the list now sees the old one or the new one, never half.
        let _ = fs::remove_file(&new);
        let mut file = system::create_private_file(&new)?;
        file.write_all(lines.collect::<String>().as_bytes())?;
        file.sync_all()?;
        drop(file);
        Ok(fs::rename(new, self.list())?)
    }

    fn list(&self) -> PathBuf {
        self.folder.join("clients")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Fingerprint {
        Identity::generate().unwrap().0.fingerprint()
    }

    #[test]
    fn keys_and_clients_are_kept() {
        let folder = std::env::temp_dir().join(format!("flow-keys-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let open = || Keys::new(Some(folder.clone())).unwrap();
        let first = open().identity().unwrap().fingerprint();
        assert_eq!(open().identity().unwrap().fingerprint(), first);

        let (laptop, tablet) = (key(), key());
        assert!(open().clients().unwrap().is_empty());
        open().approve(laptop, "my old laptop").unwrap();
        open().approve(tablet, "").unwrap();
        open().approve(laptop, "laptop").unwrap();
        assert!(open().approve(key(), "two\nlines").is_err());
        let names = |keys: Keys| -> Vec<_> {
            let clients = keys.clients().unwrap().into_iter();
            clients.map(|c| (c.key, c.name)).collect()
        };
        assert_eq!(
            names(open()),
            [(tablet, String::new()), (laptop, "laptop".into())]
        );
        assert!(open().forget(tablet).unwrap());
        assert!(!open().forget(tablet).unwrap());
        assert_eq!(names(open()), [(laptop, "laptop".into())]);

        fs::write(folder.join("clients"), "nonsense\n").unwrap();
        assert!(open().clients().is_err());
        fs::write(folder.join("host.key"), "nonsense").unwrap();
        assert!(open().identity().is_err());
        fs::remove_dir_all(&folder).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn others_cannot_read_the_key() {
        use std::os::unix::fs::PermissionsExt;
        let folder = std::env::temp_dir().join(format!("flow-private-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let keys = Keys::new(Some(folder.clone())).unwrap();
        keys.identity().unwrap();
        let path = folder.join("host.key");
        let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&folder), mode(&path)), (0o700, 0o600));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(keys.identity().is_err());
        fs::remove_dir_all(&folder).unwrap();
    }
}
