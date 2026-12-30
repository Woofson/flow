//! This computer's key, and the list of clients that may connect.

use std::{
    error::Error,
    fs,
    io::{self, Write},
    path::PathBuf,
};

use flow_core::{
    identity::{Fingerprint, Identity},
    key_file::load_or_create,
    rights::Rights,
};

use crate::system;

const MAX_NAME: usize = 64;
pub const NOT_A_NAME: &str = "a name is one line of at most 64 letters";

pub fn is_name(name: &str) -> bool {
    name.len() <= MAX_NAME && !name.chars().any(char::is_control)
}

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone)]
pub struct Keys {
    folder: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Client {
    pub key: Fingerprint,
    pub name: String,
    pub rights: Rights,
}

impl Keys {
    /// Uses the usual place for settings if there is no `folder`.
    pub fn new(folder: Option<PathBuf>) -> Result<Self> {
        let usual = || system::settings_folder().ok_or("there is no folder for settings");
        let folder = folder.map_or_else(usual, Ok)?;
        system::create_private_folder(&folder).map_err(|e| {
            let place = folder.display();
            let hint = if cfg!(windows) {
                ". The keys of an installed host need administrator rights"
            } else {
                ""
            };
            format!("cannot use {place}: {e}{hint}")
        })?;
        Ok(Self { folder })
    }

    /// Reads the key, or makes one the first time.
    pub fn identity(&self) -> Result<Identity> {
        let path = self.folder.join("host.key");
        load_or_create(&path, system::create_private_file, system::check_private)
    }

    /// Each line has a key, a name, and after a tab what the client may do. Lines from before
    /// there were rights end after the name, and those clients may do everything.
    pub fn clients(&self) -> Result<Vec<Client>> {
        let text = match fs::read_to_string(self.list()) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{}: {e}", self.list().display()).into()),
        };
        let lines = text.lines().enumerate().filter(|(_, l)| !l.is_empty());
        lines
            .map(|(number, line)| {
                let wrong =
                    |e: &dyn Error| format!("{}, line {}: {e}", self.list().display(), number + 1);
                let (who, rights) = match line.split_once('\t') {
                    Some((who, rights)) => (who, rights.parse().map_err(|e| wrong(&e))?),
                    None => (line, Rights::ALL),
                };
                let (key, name) = who.split_once(' ').unwrap_or((who, ""));
                Ok(Client {
                    key: key.parse().map_err(|e| wrong(&e))?,
                    name: name.to_owned(),
                    rights,
                })
            })
            .collect()
    }

    /// Lets a client connect from now on, and returns what it may do. A client that is on the
    /// list keeps its name and its rights where nothing new is given. A new one may do
    /// everything then.
    pub fn approve(
        &self,
        key: Fingerprint,
        name: Option<&str>,
        rights: Option<Rights>,
    ) -> Result<Rights> {
        if name.is_some_and(|n| !is_name(n)) {
            return Err(NOT_A_NAME.into());
        }
        let mut clients = self.clients()?;
        // The first one counts, if somebody has written it there twice.
        let old = clients.iter().find(|c| c.key == key);
        let (old_name, old_rights) = old.map_or((String::new(), Rights::ALL), |old| {
            (old.name.clone(), old.rights)
        });
        clients.retain(|c| c.key != key);
        let rights = rights.unwrap_or(old_rights);
        clients.push(Client {
            key,
            name: name.map_or(old_name, str::to_owned),
            rights,
        });
        self.save(&clients)?;
        Ok(rights)
    }

    /// Changes a client where something new is given. One that somebody has removed meanwhile
    /// stays away.
    pub fn change(
        &self,
        key: Fingerprint,
        name: Option<&str>,
        rights: Option<Rights>,
    ) -> Result<()> {
        if name.is_some_and(|n| !is_name(n)) {
            return Err(NOT_A_NAME.into());
        }
        let mut clients = self.clients()?;
        let mut found = false;
        for client in clients.iter_mut().filter(|c| c.key == key) {
            if let Some(name) = name {
                client.name = name.to_owned();
            }
            client.rights = rights.unwrap_or(client.rights);
            found = true;
        }
        if !found {
            return Err("this machine is not on the list any more".into());
        }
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
        let lines = clients
            .iter()
            .map(|c| format!("{} {}\t{}\n", c.key, c.name, c.rights));
        let new = self.folder.join("clients.new");
        // A host that reads the list now sees the old one or the new one, never half.
        let _ = fs::remove_file(&new);
        let mut file = system::create_private_file(&new)?;
        file.write_all(lines.collect::<String>().as_bytes())?;
        file.sync_all()?;
        drop(file);
        Ok(fs::rename(new, self.list())?)
    }

    /// Is there while somebody shows a code for pairing.
    pub fn pairing(&self) -> PathBuf {
        self.folder.join("pairing")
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
        let approve = |key, name| open().approve(key, name, None);
        approve(laptop, Some("my old laptop")).unwrap();
        approve(tablet, None).unwrap();
        approve(laptop, Some("laptop")).unwrap();
        assert!(approve(key(), Some("two\nlines")).is_err());
        assert!(approve(key(), Some("a\twatch")).is_err());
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

    #[test]
    fn rights_stay_until_somebody_changes_them() {
        let folder = std::env::temp_dir().join(format!("flow-rights-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let keys = Keys::new(Some(folder.clone())).unwrap();
        let list = folder.join("clients");
        let (old, new) = (key(), key());
        // From before there were rights.
        fs::write(&list, format!("{old} my laptop\n")).unwrap();
        assert_eq!(keys.clients().unwrap()[0].rights, Rights::ALL);

        assert_eq!(keys.approve(new, None, None).unwrap(), Rights::ALL);
        let watch = Some(Rights::WATCH);
        assert_eq!(keys.approve(old, None, watch).unwrap(), Rights::WATCH);
        // Another name gives no rights back.
        assert_eq!(keys.approve(old, Some("tv"), None).unwrap(), Rights::WATCH);
        let clients = keys.clients().unwrap();
        let clients: Vec<_> = clients
            .iter()
            .map(|c| (c.key, &*c.name, c.rights))
            .collect();
        assert_eq!(
            clients,
            [(new, "", Rights::ALL), (old, "tv", Rights::WATCH)]
        );

        // Nothing is left of a line that was there twice.
        fs::write(&list, format!("{old} tv\twatch\n{old} tv\n")).unwrap();
        assert_eq!(keys.approve(old, None, None).unwrap(), Rights::WATCH);
        assert_eq!(keys.clients().unwrap().len(), 1);

        // A change keeps the order, and brings nobody back.
        assert_eq!(keys.approve(new, Some("z13"), None).unwrap(), Rights::ALL);
        keys.change(old, Some("television"), Some(Rights::ALL))
            .unwrap();
        let clients = keys.clients().unwrap();
        assert_eq!(
            (&*clients[0].name, clients[0].rights),
            ("television", Rights::ALL)
        );
        assert_eq!((clients[1].key, &*clients[1].name), (new, "z13"));
        assert!(keys.change(old, Some("a\twatch"), None).is_err());
        assert!(keys.forget(old).unwrap());
        assert!(
            keys.change(old, Some("television"), Some(Rights::ALL))
                .is_err()
        );
        assert_eq!(keys.clients().unwrap().len(), 1);

        // Whatever is wrong with a line, nobody gets more than they should.
        for wrong in ["\t", "\tall", "\twatch\tcontrol", "\tcontrol "] {
            fs::write(&list, format!("{old} tv{wrong}\n")).unwrap();
            assert!(keys.clients().is_err(), "{wrong:?}");
        }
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
