//! The icon of the host in the bar of the desktop, and messages when nobody sees a
//! terminal.

use std::{collections::HashMap, os::unix::process::CommandExt, process::Command};

use flow_core::{
    logo::icon,
    tray::{Choice, Status},
};
use ksni::{
    Icon, MenuItem, ToolTip, Tray,
    blocking::TrayMethods,
    menu::{MenuItem::Separator, StandardItem},
};
use zbus::{Connection, Variant};

use crate::menu::Entry;

type Error = Box<dyn std::error::Error + Send + Sync>;

const NAME: &str = "Remote Host";
/// Bars take the size that fits best.
const SIZES: [usize; 5] = [16, 22, 32, 48, 64];

struct HostTray<F> {
    status: Status,
    choose: F,
}

impl<F: Fn(Choice) + Send + 'static> Tray for HostTray<F> {
    // Clicking with either button opens the menu.
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        "remote-host".into()
    }

    fn title(&self) -> String {
        NAME.into()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        let lit = self.status.is_connected();
        let icons = SIZES.map(|size| {
            let bytes = icon(size, lit);
            let (pixels, _) = bytes.as_chunks::<4>();
            // The desktop wants how solid it is first.
            let data = pixels
                .iter()
                .flat_map(|[red, green, blue, solid]| [*solid, *red, *green, *blue]);
            Icon {
                width: size as i32,
                height: size as i32,
                data: data.collect(),
            }
        });
        icons.into()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: NAME.into(),
            description: self.status.text(),
            ..ToolTip::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |choice: Choice, enabled| {
            StandardItem {
                label: choice.text().into(),
                enabled,
                activate: Box::new(move |tray: &mut Self, _| (tray.choose)(choice)),
                ..StandardItem::default()
            }
            .into()
        };
        let status = StandardItem {
            // One of these would be taken for a sign that the next letter is a shortcut.
            label: self.status.text().replace('_', "__"),
            enabled: false,
            ..StandardItem::default()
        };
        let choices = Choice::ALL.map(|choice| {
            let can = choice != Choice::Disconnect || self.status.is_connected();
            item(choice, can)
        });
        [status.into(), Separator]
            .into_iter()
            .chain(choices)
            .collect()
    }
}

/// Shows the icon until `next` has nothing new to show any more. `choose` hears what the
/// user picks from the menu. Without a bar, it waits for one.
pub fn run(
    mut next: impl FnMut() -> Option<Status>,
    choose: impl Fn(Choice) + Send + 'static,
) -> Result<(), Error> {
    let tray = HostTray {
        status: Status::Waiting,
        choose,
    };
    let shown = tray.assume_sni_available(true).spawn()?;
    while let Some(status) = next() {
        shown.update(|tray| tray.status = status);
    }
    shown.shutdown().wait();
    Ok(())
}

/// Ctrl+C in a terminal does not end this program too.
pub fn keep_apart(command: &mut Command) {
    command.process_group(0);
}

/// Opens this address of the internet in the browser of the user.
pub fn open_link(link: &str) -> std::io::Result<()> {
    let mut command = Command::new("xdg-open");
    keep_apart(&mut command);
    let quiet = std::process::Stdio::null;
    command
        .arg(link)
        .stdin(quiet())
        .stdout(quiet())
        .stderr(quiet());
    let mut program = command.spawn()?;
    // Somebody has to ask how it ended, or it stays in the list of programs.
    std::thread::spawn(move || program.wait());
    Ok(())
}

/// Shows a message of this program on the desktop.
pub fn tell(who: Entry, text: &str) -> Result<(), Error> {
    let options = HashMap::<&str, Variant<'_>>::new();
    let actions: &[&str] = &[];
    let desktop = "org.freedesktop.Notifications";
    // Name, what it replaces, icon, title, text, buttons, options, and how long it stays.
    let message = (
        who.name, 0_u32, who.file, who.name, text, actions, options, -1_i32,
    );
    zbus::block_on(async {
        let bus = Connection::session().await?;
        let path = "/org/freedesktop/Notifications";
        bus.call_method(Some(desktop), path, Some(desktop), "Notify", &message)
            .await
    })?;
    Ok(())
}
