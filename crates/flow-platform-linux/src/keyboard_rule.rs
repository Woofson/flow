//! The right to make a keyboard. Most Linuxes keep `/dev/uinput` for the administrator. A rule
//! for udev gives it to whoever is signed in at the computer itself, as Steam's rule does.

use std::{
    fs::OpenOptions,
    io::{self, IsTerminal},
    path::Path,
    process::Command,
};

const DEVICE: &str = "/dev/uinput";

/// Runs with the rights of the administrator, so nothing in it comes from outside. The number
/// of the file has to be below 73, where systemd acts on the tag.
const ALLOW: &str = r#"set -eu
umask 022
mkdir -p /etc/udev/rules.d
cat > /etc/udev/rules.d/60-remote-host.rules <<'END'
# Remote Host: whoever is signed in at this computer may make a virtual keyboard.
# Written by "remote-host allow-keyboard", removed by "remote-host allow-keyboard --remove".
KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", OPTIONS+="static_node=uinput"
END
modprobe uinput 2>/dev/null || true
udevadm control --reload
udevadm trigger --settle --name-match=uinput
"#;

/// Afterwards, the rules of other programs count again, such as Steam's.
const REMOVE: &str = r#"set -eu
rm -f /etc/udev/rules.d/60-remote-host.rules
udevadm control --reload
setfacl -b /dev/uinput 2>/dev/null || true
udevadm trigger --settle --name-match=uinput
"#;

/// Whether this user may make a keyboard.
pub fn is_allowed() -> bool {
    OpenOptions::new().write(true).open(DEVICE).is_ok()
}

/// What to tell the user if making one failed.
pub(crate) fn explain(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::PermissionDenied => "the host may not make a virtual keyboard yet. \
             Run this on the host, not on the client: remote-host allow-keyboard"
            .into(),
        _ => format!("cannot use {DEVICE} for a keyboard: {error}"),
    }
}

/// Adds the rule or removes it. Asks for the password of the administrator.
pub fn set(allow: bool) -> io::Result<()> {
    let script = if allow { ALLOW } else { REMOVE };
    let status = as_administrator(script)?.status()?;
    match status.success() {
        true => Ok(()),
        false => Err(io::Error::other("it was refused or did not work")),
    }
}

fn as_administrator(script: &str) -> io::Result<Command> {
    let shell = ["/bin/sh", "-c", script];
    if rustix::process::geteuid().is_root() {
        let mut command = Command::new(shell[0]);
        command.args(&shell[1..]);
        return Ok(command);
    }
    // Only in a terminal can sudo ask. The other one asks in a window.
    let sudo = io::stdin().is_terminal().then_some("/usr/bin/sudo");
    let ways = sudo.into_iter().chain(["/usr/bin/pkexec"]);
    let way = ways.into_iter().find(|way| Path::new(way).exists());
    let way = way.ok_or_else(|| {
        io::Error::other("there is no sudo or pkexec; run this command as the administrator")
    })?;
    let mut command = Command::new(way);
    command.args(shell);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_right_says_what_to_do_and_where() {
        let text = explain(&io::Error::from_raw_os_error(13));
        assert!(text.contains("on the host") && text.contains("remote-host allow-keyboard"));
        let other = explain(&io::Error::from_raw_os_error(2));
        assert!(other.contains("No such file") && !other.contains("allow-keyboard"));
    }

    #[test]
    fn the_scripts_are_valid_and_use_the_same_file() {
        for script in [ALLOW, REMOVE] {
            let mut check = Command::new("/bin/sh");
            assert!(check.args(["-n", "-c", script]).status().unwrap().success());
            assert!(script.contains(" /etc/udev/rules.d/60-remote-host.rules"));
        }
    }
}
