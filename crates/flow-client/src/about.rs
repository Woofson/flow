//! What "About" says, and the text for a report of a problem. Nothing here asks the internet.

use std::{fs, path::Path};

use flow_proto::control::{VERSION, Version};

use crate::{
    machines::{Machine, label},
    meter::Meter,
    system,
};

pub const SOURCE: &str = "https://github.com/Woofson/flow";
/// How the last picture was decoded.
const FILE: &str = "decoded";

/// Which program this is, for people.
pub fn version() -> String {
    let build = env!("REMOTE_BUILD");
    match env!("CARGO_PKG_VERSION") {
        "0.0.0" => format!("Not released yet, build {build}"),
        version => format!("Version {version}, build {build}"),
    }
}

/// What the client knows about this computer and the hosts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub system: String,
    pub graphics: Option<String>,
    /// What the user calls a machine, and what is known about its host.
    pub hosts: Vec<(String, String)>,
}

impl Facts {
    pub fn new(folder: &Path, machines: &[Machine]) -> Self {
        let graphics = fs::read_to_string(folder.join(FILE)).unwrap_or_default();
        let graphics = graphics.lines().next().map(plain);
        let hosts = machines.iter().filter_map(|m| Some((label(m), host(m)?)));
        Self {
            system: plain(&system::system_details()),
            graphics: graphics.filter(|text| !text.is_empty()),
            hosts: hosts.collect(),
        }
    }

    /// For a report of a problem. It has no key, address or name of a computer.
    pub fn report(&self) -> String {
        let Version { major, minor } = VERSION;
        let graphics = self.graphics.as_deref().unwrap_or("not known yet");
        let mut text = format!(
            "Remote Client: {}, protocol {major}.{minor}\nSystem: {}\nGraphics: {graphics}\n",
            version(),
            self.system,
        );
        for (_, host) in &self.hosts {
            text += &format!("Host: {host}\n");
        }
        text
    }
}

/// A short line without anything that cannot be seen.
fn plain(text: &str) -> String {
    let plain = text.chars().filter(|c| !c.is_control());
    plain.take(200).collect::<String>().trim().into()
}

/// Such as "Windows 11, protocol 0.10, older than this client".
fn host(machine: &Machine) -> Option<String> {
    let Version { major, minor } = machine.protocol?;
    let system = machine.system.as_ref().map(|system| plain(&system.name));
    let system = system.filter(|name| !name.is_empty());
    let system = system.unwrap_or_else(|| "unknown system".into());
    let than = match (major, minor).cmp(&(VERSION.major, VERSION.minor)) {
        std::cmp::Ordering::Less => ", older than this client",
        std::cmp::Ordering::Equal => "",
        std::cmp::Ordering::Greater => ", newer than this client",
    };
    Some(format!("{system}, protocol {major}.{minor}{than}"))
}

/// Remembers how this computer decodes, if it has begun to. Only this page shows it, so it
/// does not matter if that fails.
pub fn remember(folder: &Path, meter: &Meter) {
    let Some((chip, method)) = meter.decoder() else {
        return;
    };
    let text = format!("{chip}, decodes with {method}\n");
    let file = folder.join(FILE);
    if fs::read_to_string(&file).ok().as_ref() != Some(&text) {
        let _ = fs::write(file, text);
    }
}

#[cfg(test)]
mod tests {
    use flow_core::identity::Identity;
    use flow_decode::Method;
    use flow_proto::control::System;

    use super::*;
    use crate::machines::Wants;

    fn machine(name: &str, minor: Option<u16>) -> Machine {
        Machine {
            key: Identity::generate().unwrap().0.fingerprint(),
            address: "10.11.12.13:47600".parse().unwrap(),
            name: name.into(),
            used: Some(5),
            system: Some(System {
                kind: System::WINDOWS,
                name: "Windows 11".into(),
            }),
            icon: None,
            wants: Wants::default(),
            limits: None,
            protocol: minor.map(|minor| Version { major: 0, minor }),
        }
    }

    #[test]
    fn a_report_has_no_key_address_or_name() {
        let folder = std::env::temp_dir().join(format!("remote-about-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let machines = [
            machine("secretname", Some(VERSION.minor)),
            machine("", Some(3)),
            machine("another", Some(60_000)),
            machine("never-used", None),
        ];
        let before = Facts::new(&folder, &machines);
        assert_eq!(before.graphics, None);
        let meter = Meter::new("secrethost".into());
        remember(&folder, &meter);
        assert_eq!(Facts::new(&folder, &machines), before);
        meter.host_is("secrethost");
        meter.has_chip("A Chip\u{1b}[2J");
        meter.decodes_with(Method::Vulkan);
        remember(&folder, &meter);
        let facts = Facts::new(&folder, &machines);
        assert_eq!(facts.hosts.len(), 3);
        let report = facts.report();
        println!("{report}");
        for wanted in [
            "Graphics: A Chip[2J, decodes with vulkan\n",
            "Host: Windows 11, protocol 0.3, older than this client\n",
            "protocol 0.60000, newer than this client\n",
        ] {
            assert!(report.contains(wanted), "{wanted}");
        }
        let mut secrets = vec!["10.11".to_owned(), "47600".into(), "secret".into()];
        secrets.extend(["another".into(), "never-used".into()]);
        secrets.push(folder.display().to_string());
        secrets.extend(machines.iter().map(|m| m.key.to_string()));
        let computer = system::host_name();
        // Some are called like their system.
        if !system::system_details().contains(&computer) {
            secrets.push(computer);
        }
        for secret in secrets {
            assert!(!report.contains(&secret), "{secret}");
        }
        assert!(report.chars().all(|c| c == '\n' || !c.is_control()));
        fs::remove_dir_all(&folder).unwrap();
    }
}
