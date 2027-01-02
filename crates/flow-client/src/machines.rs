//! The hosts that this client has paired with.

use std::{
    error::Error,
    fs::{self, File},
    io::{self, Write},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use flow_core::{identity::Fingerprint, pairing::tidy_name};
use flow_decode::Method;
use flow_proto::control::{System, Version};

use crate::{icons::Icon, size::Choice, system};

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
    pub wants: Wants,
    /// Whether it can keep the video below a bitrate, once that is known.
    pub limits: Option<bool>,
    /// The protocol of its host at the last connection.
    pub protocol: Option<Version>,
}

/// How the user wants to see a machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wants {
    /// The size of its screen. The usual one, if nothing was chosen.
    pub size: Option<Choice>,
    /// The picture begins in full screen.
    pub full_screen: bool,
    /// Its own speakers play its sound, and not those of this computer.
    pub sound_there: bool,
    /// What is copied on one side cannot be pasted on the other.
    pub own_clipboard: bool,
    /// The one that suits the graphics chip, if nothing was chosen.
    pub decoder: Option<Method>,
    /// The most that the video may use, in Mbit/s. What the host allows, if nothing was chosen.
    pub most: Option<u16>,
}

impl Wants {
    /// The most that the video may use, in bits per second.
    pub fn bits(&self) -> Option<u32> {
        self.most.map(|most| u32::from(most) * 1_000_000)
    }

    /// What is not as usual, with names for the list of machines.
    fn parts(&self) -> Vec<(&'static str, String)> {
        let size = self.size.map(|size| ("size", size.write()));
        let full = self.full_screen.then(|| ("start", "full-screen".into()));
        let sound = self.sound_there.then(|| ("sound", "there".into()));
        let decoder = self.decoder.map(|method| ("decoder", method.to_string()));
        let most = self.most.map(|most| ("bitrate", most.to_string()));
        let clipboard = self.own_clipboard.then(|| ("clipboard", "own".into()));
        [size, full, sound, decoder, most, clipboard]
            .into_iter()
            .flatten()
            .collect()
    }

    /// Values of newer versions are as if there were none.
    fn read(&mut self, name: &str, value: &str) {
        match name {
            "size" => self.size = Choice::read(value),
            "start" => self.full_screen = value == "full-screen",
            "sound" => self.sound_there = value == "there",
            "clipboard" => self.own_clipboard = value == "own",
            "decoder" => self.decoder = value.parse().ok(),
            "bitrate" => self.most = value.parse().ok().filter(|most| (1..=500).contains(most)),
            _ => {}
        }
    }
}

fn with_key(all: &mut [Machine], key: Fingerprint) -> Result<&mut Machine> {
    let machine = all.iter_mut().find(|m| m.key == key);
    Ok(machine.ok_or("this machine is not on the list any more")?)
}

/// What to call a machine, also if it has no name.
pub fn label(machine: &Machine) -> String {
    if machine.name.is_empty() {
        short(machine.address)
    } else {
        machine.name.clone()
    }
}

pub const NO_ADDRESS: &str = "Type the address that the other machine shows, such as 192.168.1.10";

/// Adds a letter that somebody types, if it can be part of an address.
pub fn type_address(text: &mut String, letter: char) {
    // The longest address is shorter than this.
    if (letter.is_ascii_hexdigit() || ".:[]%".contains(letter)) && text.len() < 60 {
        text.push(letter);
    }
}

/// The same for a name.
pub fn type_name(text: &mut String, letter: char) {
    if !letter.is_control() && text.len() + letter.len_utf8() <= 64 {
        text.push(letter);
    }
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

    /// Whoever changes the list waits here until it is their turn: the picture of a machine
    /// is another program, and saves something too. The turn ends with the file.
    fn turn(&self) -> Result<File> {
        let mut options = File::options();
        let options = options.write(true).create(true).truncate(false);
        let file = options.open(self.folder.join("machines.lock"))?;
        // Some network drives cannot do it, and it is rarely needed.
        let _ = file.lock();
        Ok(file)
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
            let (mut system, mut icon, mut limits) = (None, None, None);
            let mut protocol = None;
            let mut wants = Wants::default();
            for part in more {
                match part.split_once('=')? {
                    ("system", text) => {
                        let (kind, name) = text.split_once(' ')?;
                        let (kind, name) = (kind.parse().ok()?, name.to_owned());
                        system = Some(System { kind, name });
                    }
                    ("icon", name) => icon = Icon::find(name),
                    ("limits", text) => limits = Some(text == "yes"),
                    ("protocol", text) => {
                        let numbers = text.split_once('.');
                        protocol = numbers.and_then(|(major, minor)| {
                            let (major, minor) = (major.parse().ok()?, minor.parse().ok()?);
                            Some(Version { major, minor })
                        });
                    }
                    // It may be from a newer version.
                    (name, value) => wants.read(name, value),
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
                wants,
                limits,
                protocol,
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
        let _turn = self.turn()?;
        let mut all = self.all()?;
        let known = all.iter().find(|old| old.key == new.key);
        if let Some(known) = known {
            new.used = new.used.or(known.used);
            new.system = new.system.or(known.system.clone());
            new.icon = new.icon.or(known.icon);
            new.wants = known.wants.clone();
            new.limits = new.limits.or(known.limits);
            new.protocol = new.protocol.or(known.protocol);
            if !known.name.is_empty() {
                new.name = known.name.clone();
            }
        }
        all.retain(|old| old.key != new.key && old.address != new.address);
        all.push(new.clone());
        self.write(&all)?;
        Ok(new)
    }

    /// Changes what the machine with this key is called, and where it is.
    pub fn change(&self, key: Fingerprint, name: &str, address: SocketAddr) -> Result<()> {
        if name.is_empty() || name != tidy_name(name) {
            return Err("a name is one line of at most 64 letters".into());
        }
        let _turn = self.turn()?;
        let mut all = self.all()?;
        if let Some(other) = all.iter().find(|m| m.address == address && m.key != key) {
            return Err(format!("{} has this address already", other.name).into());
        }
        let machine = with_key(&mut all, key)?;
        (machine.name, machine.address) = (name.into(), address);
        self.write(&all)
    }

    /// Without an `icon`, the machine has the one of its system.
    pub fn pick_icon(&self, key: Fingerprint, icon: Option<Icon>) -> Result<()> {
        let _turn = self.turn()?;
        let mut all = self.all()?;
        with_key(&mut all, key)?.icon = icon;
        self.write(&all)
    }

    /// Changes how the user wants to see the machine with this key. Returns all of it.
    pub fn prefer(&self, key: Fingerprint, change: impl FnOnce(&mut Wants)) -> Result<Wants> {
        let _turn = self.turn()?;
        let mut all = self.all()?;
        let machine = with_key(&mut all, key)?;
        change(&mut machine.wants);
        let wants = machine.wants.clone();
        self.write(&all)?;
        Ok(wants)
    }

    /// Forgets everything about the machine with this key.
    pub fn remove(&self, key: Fingerprint) -> Result<()> {
        let _turn = self.turn()?;
        let mut all = self.all()?;
        all.retain(|m| m.key != key);
        self.write(&all)
    }

    /// Remembers that the machine with this key was used now.
    pub fn used(&self, key: Fingerprint) -> Result<()> {
        let _turn = self.turn()?;
        let mut all = self.all()?;
        for machine in all.iter_mut().filter(|m| m.key == key) {
            machine.used = Some(today());
        }
        self.write(&all)
    }

    /// Remembers what the host with this key speaks, and whether it can keep the video below a
    /// bitrate.
    pub fn speaks(&self, key: Fingerprint, version: Version, limits: bool) -> Result<()> {
        let _turn = self.turn()?;
        let mut all = self.all()?;
        let machine = with_key(&mut all, key)?;
        let old = (
            machine.protocol.replace(version),
            machine.limits.replace(limits),
        );
        if old == (Some(version), Some(limits)) {
            return Ok(());
        }
        self.write(&all)
    }

    /// Remembers what runs on the machine with this key.
    pub fn runs(&self, key: Fingerprint, system: &System) -> Result<()> {
        let _turn = self.turn()?;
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
            if let Some(limits) = m.limits {
                line += if limits {
                    "\tlimits=yes"
                } else {
                    "\tlimits=no"
                };
            }
            if let Some(Version { major, minor }) = m.protocol {
                line += &format!("\tprotocol={major}.{minor}");
            }
            for (name, value) in m.wants.parts() {
                line += &format!("\t{name}={value}");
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
            wants: Wants::default(),
            limits: None,
            protocol: None,
        }
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("flow-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        system::create_private_folder(&folder).unwrap();
        folder
    }

    #[test]
    fn each_machine_has_its_own_settings() {
        let folder = folder("wants");
        let machines = Machines::new(&folder);
        let (first, second) = (machine("10.0.0.2", "tv"), machine("10.0.0.3", "cad"));
        machines.keep(first.clone()).unwrap();
        machines.keep(second.clone()).unwrap();
        let before = fs::read_to_string(folder.join("machines")).unwrap();
        for decoder in [
            None,
            Some(Method::Vulkan),
            Some(Method::Vaapi),
            Some(Method::Software),
        ] {
            for size in [
                None,
                Some(Choice::Window),
                Some(Choice::Monitor),
                Some(Choice::Size(3440, 1440)),
            ] {
                for on in [true, false] {
                    let new = Wants {
                        size,
                        full_screen: on,
                        sound_there: !on,
                        own_clipboard: on,
                        decoder,
                        most: None,
                    };
                    let kept = machines
                        .prefer(first.key, |wants| *wants = new.clone())
                        .unwrap();
                    assert_eq!(kept, new);
                    assert_eq!(machines.find("tv").unwrap().wants, new);
                }
            }
        }
        for most in [None, Some(1), Some(500)] {
            let kept = machines
                .prefer(first.key, |wants| wants.most = most)
                .unwrap();
            assert_eq!(machines.find("tv").unwrap().wants, kept);
        }
        for can in [true, false] {
            let version = Version {
                major: 0,
                minor: 11,
            };
            machines.speaks(first.key, version, can).unwrap();
            let known = machines.find("tv").unwrap();
            assert_eq!((known.limits, known.protocol), (Some(can), Some(version)));
        }
        // A new name, a connection and pairing again do not touch them.
        let wants = machines
            .prefer(first.key, |wants| wants.size = Some(Choice::Monitor))
            .unwrap();
        machines.change(first.key, "TV 2", first.address).unwrap();
        machines.used(first.key).unwrap();
        machines.keep(first.clone()).unwrap();
        assert_eq!(machines.find("tv 2").unwrap().wants, wants);
        assert_eq!(machines.find("tv 2").unwrap().limits, Some(false));
        assert!(machines.find("tv 2").unwrap().protocol.is_some());
        assert_eq!(machines.find("cad").unwrap().wants, Wants::default());
        assert!(
            before.contains(
                &fs::read_to_string(folder.join("machines"))
                    .unwrap()
                    .lines()
                    .next()
                    .unwrap()
                    .to_owned()
            )
        );

        machines.remove(first.key).unwrap();
        assert!(machines.prefer(first.key, |_| {}).is_err());
        // Nonsense, and what a newer version writes.
        let text = format!(
            "{} 10.0.0.1:1 a\t\tsize=1x1\tstart=upside-down\tsound=\tdecoder=quantum\tbitrate=0\tprotocol=1\n",
            second.key
        );
        fs::write(folder.join("machines"), text).unwrap();
        assert_eq!(machines.all().unwrap()[0].wants, Wants::default());
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn nobody_overwrites_what_another_one_saves() {
        let folder = folder("turns");
        let machines: Vec<_> = (1..=4)
            .map(|n| machine(&format!("10.0.0.{n}"), "x"))
            .collect();
        for machine in &machines {
            Machines::new(&folder).keep(machine.clone()).unwrap();
        }
        std::thread::scope(|scope| {
            for machine in &machines {
                scope.spawn(|| {
                    for on in [true, false, true, false, true] {
                        let list = Machines::new(&folder);
                        let wants = list.prefer(machine.key, |w| w.full_screen = on);
                        assert_eq!(wants.unwrap().full_screen, on);
                        list.used(machine.key).unwrap();
                    }
                });
            }
        });
        let all = Machines::new(&folder).all().unwrap();
        assert_eq!(all.len(), 4);
        assert!(all.iter().all(|m| m.wants.full_screen && m.used.is_some()));
        fs::remove_dir_all(&folder).unwrap();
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
        machines.change(first.key, "tv", place).unwrap();
        assert_eq!(machines.find("tv").unwrap().address, place);
        let again = machines.keep(first.clone()).unwrap();
        assert_eq!((&*again.name, again.address), ("tv", first.address));
        for name in ["", " tv", "a\tb", "a\nb", &"x".repeat(65)] {
            assert!(machines.change(first.key, name, place).is_err(), "{name:?}");
        }
        assert!(machines.change(first.key, "tv", second.address).is_err());
        // So does its icon, and what runs on it.
        let system = |name: &str| System {
            kind: System::LINUX,
            name: name.into(),
        };
        for icon in Icon::ALL {
            machines.pick_icon(first.key, Some(icon)).unwrap();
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
        assert!(machines.change(first.key, "tv", place).is_err());
        assert!(machines.pick_icon(first.key, None).is_err());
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
