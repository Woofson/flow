//! The menu with what the computer in front of the user does itself when its keys are
//! pressed, so that it has to be sent to the host in another way.

use flow_decode::Item;
use flow_proto::control::{Capability, Special};

/// Numbers of keys on Linux.
const CTRL_SHIFT_ESC: &[u16] = &[29, 42, 1];

/// How to do what a line says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// The host does it when it is asked.
    Ask(Special),
    /// Ordinary keys, which every host takes.
    Press(&'static [u16]),
}

/// What the host can do. Nothing for clients that only watch.
#[derive(Clone, Debug, Default)]
pub struct Specials {
    can: Vec<Special>,
    takes_keys: bool,
}

impl Specials {
    /// For a host that takes keys and offers this.
    pub fn new(offers: &[Capability]) -> Self {
        let mut can = vec![Special::Lock, Special::CtrlAltDel];
        can.retain(|special| offers.contains(&special.needs()));
        Self {
            can,
            takes_keys: true,
        }
    }

    pub fn can(&self, special: Special) -> bool {
        self.can.contains(&special)
    }

    /// The menu: what each line does, and what to tell the user then.
    pub fn menu(&self) -> Vec<(Way, &'static str, Item)> {
        let item = |text: &str, aside: &str| Item {
            text: text.into(),
            aside: aside.into(),
            on: false,
            line: false,
        };
        let mut menu = Vec::new();
        if self.can(Special::Lock) {
            // Hosts that do both can be unlocked from here. Of the others, only some can.
            let aside = if self.can(Special::CtrlAltDel) {
                "Ctrl+Alt+Shift+L"
            } else {
                "You may have to go there"
            };
            menu.push((
                Way::Ask(Special::Lock),
                "The host was asked to lock itself",
                item("Lock", aside),
            ));
        }
        if self.can(Special::CtrlAltDel) {
            menu.push((
                Way::Ask(Special::CtrlAltDel),
                "Ctrl+Alt+Del was sent to the host",
                item("Ctrl+Alt+Del", ""),
            ));
        }
        if self.takes_keys {
            menu.push((
                Way::Press(CTRL_SHIFT_ESC),
                "Ctrl+Shift+Esc was sent to the host",
                item("Ctrl+Shift+Esc", ""),
            ));
        }
        menu
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_host_can_do_is_in_the_menu() {
        let ways = |offers: &[Capability]| {
            let menu = Specials::new(offers).menu();
            menu.into_iter().map(|(way, ..)| way).collect::<Vec<_>>()
        };
        let (lock, delete) = (Special::Lock, Special::CtrlAltDel);
        let keys = Way::Press(CTRL_SHIFT_ESC);
        let both = [lock.needs(), Capability::SOUND, delete.needs()];
        assert_eq!(ways(&both), [Way::Ask(lock), Way::Ask(delete), keys]);
        assert_eq!(ways(&both[..1]), [Way::Ask(lock), keys]);
        // An old host.
        assert_eq!(ways(&[Capability::INPUT, Capability::RESIZE]), [keys]);
        // One that lets this client only watch.
        assert!(Specials::default().menu().is_empty());
    }
}
