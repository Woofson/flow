//! The hosts that this client has paired with.

use std::{
    error::Error,
    fs,
    io::{self, Write},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use flow_core::{identity::Fingerprint, pairing::tidy_name};
use flow_proto::control::System;

use crate::{icons::Icon, system};

/// Where hosts listen if nobody says otherwise.
pub const PORT: u16 = 47600;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Machine {
    pub key: Fingerprint,
    pub address: SocketAddr,
    pub name: String,
    /// When it was used last, in seconds since 1970.
    pub used: Option<u64>,
    /// What runs on it, if it has told that.
    pub system: Option<System>,
    /// What the user has picked.
    pub icon: Option<Icon>,
}

/// Seconds since 1970.
pub fn today() -> u64 {
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    time.map_or(0, |time| time.as_secs())
}

/// An address with or without a port.
pub fn address(text: &str) -> Option<SocketAddr> {
    let alone = |ip: IpAddr| SocketAddr::new(ip, PORT);
    text.parse().ok().or_else(|| text.parse().ok().map(alone))
}

/// The address as people write it: without the port, if that is the usual one.
pub fn short(address: SocketAddr) -> String {
    // Some addresses only work together with the network card, which is a part of them.
    let card = matches!(address, SocketAddr::V6(v6) if v6.scope_id() != 0);
    if address.port() == PORT && !card {
        address.ip().to_string()
    } else {
        address.to_string()
    }
}

pub struct Machines {
    folder: PathBuf,
}

impl Machines {
    pub fn new(folder: &Path) -> Self {
        Self {
            folder: folder.to_owned(),
        }
    }

    fn file(&self) -> PathBuf {
        self.folder.join("machines")
    }

    /// Each line has a key, an address and a name. More comes after tabs: the time of the
    /// last connection, which can be empty, and then what has a name, such as `icon=tv`.
    pub fn all(&self) -> Result<Vec<Machine>> {
        let file = self.file();
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{}: {e}", file.display()).into()),
        };
        let lines = text.lines().enumerate().filter(|(_, l)| !l.is_empty());
        let read = |line: &str| {
            // Names have no tabs.
            let mut more = line.split('\t');
            let line = more.next()?;
            let used = match more.next() {
                None | Some("") => None,
                Some(used) => Some(used.parse().ok()?),
            };
            let (mut system, mut icon) = (None, None);
            for part in more {
                match part.split_once('=')? {
                    ("system", text) => {
                        let (kind, name) = text.split_once(' ')?;
                        let (kind, name) = (kind.parse().ok()?, name.to_owned());
                        system = Some(System { kind, name });
                    }
                    ("icon", name) => icon = Icon::find(name),
                    // From a newer version.
                    _ => {}
                }
            }
            let mut parts = line.splitn(3, ' ');
            Some(Machine {
                key: parts.next()?.parse().ok()?,
                address: parts.next()?.parse().ok()?,
                name: parts.next().unwrap_or_default().to_owned(),
                used,
                system,
                icon,
            })
        };
        lines
            .map(|(number, line)| {
                let wrong = || format!("{}, line {}: not a machine", file.display(), number + 1);
                read(line).ok_or_else(|| wrong().into())
            })
            .collect()
    }

    /// Keeps a machine, instead of what was known about the one with this key or address.
    /// A machine that is known already keeps the name that the user has given it. Returns
    /// what is on the list now.
    pub fn keep(&self, mut new: Machine) -> Result<Machine> {
        let mut all = self.all()?;
        let known = all.iter().find(|old| old.key == new.key);
        if let Some(known) = known {
            new.used = new.used.or(known.used);
            new.system = new.system.or(known.system.clone());
            new.icon = new.icon.or(known.icon);
            if !known.name.is_empty() {
                new.name = known.name.clone();
            }
        }
        all.retain(|old| old.key != new.key && old.address != new.address);
        all.push(new.clone());
        self.write(&all)?;
        Ok(new)
    }

    /// Changes what the machine with this key is called, where it is, and its icon.
    pub fn change(
        &self,
        key: Fingerprint,
        name: &str,
        address: SocketAddr,
        icon: Option<Icon>,
    ) -> Result<()> {
        if name.is_empty() || name != tidy_name(name) {
            return Err("a name is one line of at most 64 letters".into());
        }
        let mut all = self.all()?;
        if let Some(other) = all.iter().find(|m| m.address == address && m.key != key) {
            return Err(format!("{} has this address already", other.name).into());
        }
        let machine = all.iter_mut().find(|m| m.key == key);
        let machine = machine.ok_or("this machine is not on the list any more")?;
        (machine.name, machine.address, machine.icon) = (name.into(), address, icon);
        self.write(&all)
    }

    /// Forgets everything about the machine with this key.
    pub fn remove(&self, key: Fingerprint) -> Result<()> {
        let mut all = self.all()?;
        all.retain(|m| m.key != key);
        self.write(&all)
    }

    /// Remembers that the machine with this key was used now.
    pub fn used(&self, key: Fingerprint) -> Result<()> {
        let mut all = self.all()?;
        for machine in all.iter_mut().filter(|m| m.key == key) {
            machine.used = Some(today());
        }
        self.write(&all)
    }

    /// Remembers what runs on the machine with this key.
    pub fn runs(&self, key: Fingerprint, system: &System) -> Result<()> {
        let mut all = self.all()?;
        let system = Some(System {
            kind: system.kind,
            name: tidy_name(&system.name),
        });
        let Some(machine) = all.iter_mut().find(|m| m.key == key && m.system != system) else {
            return Ok(());
        };
        machine.system = system;
        self.write(&all)
    }

    fn write(&self, all: &[Machine]) -> Result<()> {
        let lines = all.iter().map(|m| {
            let used = m.used.map(|used| used.to_string()).unwrap_or_default();
            let mut line = format!("{} {} {}\t{used}", m.key, m.address, m.name);
            if let Some(System { kind, name }) = &m.system {
                line += &format!("\tsystem={kind} {name}");
            }
            if let Some(icon) = m.icon {
                line += &format!("\ticon={}", icon.name());
            }
            line.trim_end_matches('\t').to_owned() + "\n"
        });
        let path = self.folder.join("machines.new");
        let _ = fs::remove_file(&path);
        let mut file = system::create_private_file(&path)?;
        file.write_all(lines.collect::<String>().as_bytes())?;
        file.sync_all()?;
        drop(file);
        Ok(fs::rename(path, self.file())?)
    }

    /// The one with this address or name.
    pub fn find(&self, text: &str) -> Result<Machine> {
        let all = self.all()?;
        let found: Vec<_> = if let Some(address) = address(text) {
            all.into_iter().filter(|m| m.address == address).collect()
        } else {
            let wanted = text.to_lowercase();
            let named = |m: &Machine| m.name.to_lowercase() == wanted;
            all.into_iter().filter(named).collect()
        };
        match <[Machine; 1]>::try_from(found) {
            Ok([machine]) => Ok(machine),
            Err(none) if none.is_empty() => Err(format!(
                "{text} is not one of your machines; pair with it first: remote-client pair ADDRESS"
            )
            .into()),
            Err(_) => Err(format!("several machines are called {text}; use the address").into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use flow_core::identity::Identity;

    use super::*;

    fn machine(address: &str, name: &str) -> Machine {
        Machine {
            key: Identity::generate().unwrap().0.fingerprint(),
            address: super::address(address).unwrap(),
            name: name.into(),
            used: None,
            system: None,
            icon: None,
        }
    }

    #[test]
    fn machines_are_kept_and_found() {
        let folder = std::env::temp_dir().join(format!("flow-machines-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        system::create_private_folder(&folder).unwrap();
        let machines = Machines::new(&folder);
        assert!(machines.find("viggen").is_err());

        let viggen = machine("10.0.0.2", "Viggen");
        let griffon = machine("[fe80::1]:5000", "my griffon");
        machines.keep(viggen.clone()).unwrap();
        machines.keep(griffon.clone()).unwrap();
        for text in ["viggen", "10.0.0.2", "10.0.0.2:47600"] {
            assert_eq!(machines.find(text).unwrap(), viggen);
        }
        assert_eq!(machines.find("My Griffon").unwrap(), griffon);
        assert!(machines.find("10.0.0.2:1").is_err());
        for text in ["10.0.0.2", "10.0.0.2:5000", "fd00::1", "[fe80::1%3]:47600"] {
            assert_eq!(short(address(text).unwrap()), text);
        }

        // The time stays when the machine is paired again.
        machines.used(viggen.key).unwrap();
        let time = machines.find("viggen").unwrap().used;
        assert!(time.is_some_and(|time| time.abs_diff(today()) < 60));
        assert_eq!(machines.find("my griffon").unwrap(), griffon);
        machines.keep(viggen.clone()).unwrap();
        assert_eq!(machines.find("viggen").unwrap().used, time);
        let viggen = Machine {
            used: time,
            ..viggen
        };

        // The same machine at another address, and another one at the old address.
        let moved = Machine {
            address: address("10.0.0.3").unwrap(),
            ..viggen.clone()
        };
        machines.keep(moved.clone()).unwrap();
        assert_eq!(machines.find("viggen").unwrap(), moved);
        let other = machine("10.0.0.3", "my griffon");
        machines.keep(other.clone()).unwrap();
        assert_eq!(machines.all().unwrap(), [griffon, other]);
        assert!(machines.find("my griffon").is_err());

        // What the user changes stays, also when the machine is paired again.
        let all = machines.all().unwrap();
        let (first, second) = (all[0].clone(), all[1].clone());
        let place = address("10.0.0.9").unwrap();
        machines.change(first.key, "tv", place, None).unwrap();
        assert_eq!(machines.find("tv").unwrap().address, place);
        let again = machines.keep(first.clone()).unwrap();
        assert_eq!((&*again.name, again.address), ("tv", first.address));
        for name in ["", " tv", "a\tb", "a\nb", &"x".repeat(65)] {
            assert!(
                machines.change(first.key, name, place, None).is_err(),
                "{name:?}"
            );
        }
        assert!(
            machines
                .change(first.key, "tv", second.address, None)
                .is_err()
        );
        // So does its icon, and what runs on it.
        let system = |name: &str| System {
            kind: System::LINUX,
            name: name.into(),
        };
        for icon in Icon::ALL {
            machines.change(first.key, "tv", place, Some(icon)).unwrap();
            assert_eq!(machines.find("tv").unwrap().icon, Some(icon));
        }
        machines
            .runs(first.key, &system("Lin\tux\n icon=x"))
            .unwrap();
        let again = machines.keep(first.clone()).unwrap();
        assert_eq!(again.system, Some(system("Linux icon=x")));
        assert_eq!(again.icon, Some(Icon::Home));
        assert_eq!(machines.find("tv").unwrap(), again);
        machines.runs(second.key, &system("")).unwrap();
        assert_eq!(machines.all().unwrap()[0].system, Some(system("")));
        machines.runs(first.key, &system("Arch")).unwrap();
        machines.remove(second.key).unwrap();
        machines.keep(second.clone()).unwrap();
        machines.remove(first.key).unwrap();
        assert_eq!(machines.all().unwrap(), std::slice::from_ref(&second));
        assert!(machines.change(first.key, "tv", place, None).is_err());
        let text = fs::read_to_string(folder.join("machines")).unwrap();
        assert!(!text.contains(&first.key.to_string()));

        // What a newer version writes does no harm.
        let newer = format!("{} 10.0.0.1:1 a\t\tpicture=x\ticon=rocket\n", second.key);
        fs::write(folder.join("machines"), newer).unwrap();
        let all = machines.all().unwrap();
        assert_eq!((all[0].used, all[0].icon), (None, None));
        for wrong in [
            "\tx",
            "\t1\tsystem",
            "\t1\tsystem=x y",
            "\t1\tsystem=70000 y",
        ] {
            let text = format!("{} 10.0.0.1:1 a{wrong}\n", second.key);
            fs::write(folder.join("machines"), text).unwrap();
            assert!(machines.all().is_err(), "{wrong:?}");
        }

        fs::write(folder.join("machines"), "nonsense\n").unwrap();
        assert!(machines.all().is_err());
        fs::remove_dir_all(&folder).unwrap();
    }
}
