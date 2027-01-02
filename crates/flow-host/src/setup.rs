//! Installs the host on Windows, takes it away again, and starts it.

use std::{error::Error, ffi::OsString, fs, net::SocketAddr, path::PathBuf};

use clap::Args;
use flow_platform_windows::{
    desktop::Lock, installed, menu, rights::is_administrator, service, tray,
};

use crate::{keys::Keys, say};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// The manager looks for it too.
pub const NO_PROMPTS: &str = "--no-prompts";
pub const VIEW_ONLY: &str = "--view-only";

#[derive(Args)]
pub struct InstallArgs {
    /// Address and port to listen on.
    #[arg(long, default_value = "0.0.0.0:47600")]
    listen: SocketAddr,
    /// The highest video bitrate in Mbit/s. The network can make it lower.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=500))]
    bitrate: u32,
    /// Clients can only watch, and not use the mouse and keyboard.
    #[arg(long)]
    view_only: bool,
    /// The speakers of this computer play along. Normally, only the client plays the sound.
    #[arg(long)]
    speakers: bool,
    /// Clients can neither answer prompts for permission nor unlock this computer.
    #[arg(long)]
    no_prompts: bool,
    /// Lock this computer when a session ends: on, off, or auto, which does it only if it was
    /// locked at any time during the session.
    #[arg(long, default_value_t)]
    lock: Lock,
    /// Do not show the icon with the menu to disconnect a client and to stop the host.
    #[arg(long)]
    no_icon: bool,
    /// Take over the key and the clients from this folder, unless the installed host has
    /// its own already.
    #[arg(long)]
    keys_from: Option<PathBuf>,
    /// Keep the options of the host that is installed already, if there is one.
    #[arg(long, conflicts_with_all = ["listen", "bitrate", "view_only", "speakers", "no_prompts", "lock", "no_icon"])]
    update: bool,
    #[command(flatten)]
    tell: Tell,
}

#[derive(Args)]
pub struct UninstallArgs {
    /// Also delete the key of this host and the list of clients.
    #[arg(long)]
    forget: bool,
    #[command(flatten)]
    tell: Tell,
}

#[derive(Args)]
pub struct Tell {
    /// Nobody sees a terminal, so tell the user on the desktop how it went.
    #[arg(long, hide = true)]
    tell: bool,
}

impl Tell {
    fn about(&self, result: Result<String>) -> Result<()> {
        match (result, self.tell) {
            (Ok(text), true) => Ok(tray::inform(&text)?),
            (Ok(text), false) => {
                say(&text);
                Ok(())
            }
            (Err(e), tell) => {
                if tell {
                    let _ = tray::tell(menu::HOST, &e.to_string());
                }
                Err(e)
            }
        }
    }
}

impl InstallArgs {
    /// For the manager, which passes them on to the other parts.
    fn options(&self, keys: PathBuf) -> Vec<OsString> {
        let mut options: Vec<OsString> = vec![
            "service".into(),
            "--listen".into(),
            self.listen.to_string().into(),
            "--bitrate".into(),
            self.bitrate.to_string().into(),
            "--lock".into(),
            self.lock.to_string().into(),
            "--settings".into(),
            keys.into(),
        ];
        for (wanted, name) in [
            (self.view_only, VIEW_ONLY),
            (self.speakers, "--speakers"),
            (self.no_prompts, NO_PROMPTS),
            (self.no_icon, "--no-icon"),
        ] {
            if wanted {
                options.push(name.into());
            }
        }
        options
    }
}

/// Asks for administrator rights if this program does not have them. Returns whether that
/// other program did the work.
fn elsewhere() -> Result<bool> {
    if is_administrator() {
        return Ok(false);
    }
    match installed::again_as_administrator()? {
        0 => Ok(true),
        _ => Err(
            "it did not work; look at the message, or try it in a terminal that \
                  runs as administrator"
                .into(),
        ),
    }
}

pub fn install(args: &InstallArgs) -> Result<()> {
    if args.keys_from.as_ref().is_some_and(|f| !f.is_absolute()) {
        return Err("the folder with the key has to be a full path".into());
    }
    if elsewhere()? {
        return Ok(());
    }
    args.tell.about(try_install(args))
}

fn try_install(args: &InstallArgs) -> Result<String> {
    let ran = service::stop()?;
    replace(args).inspect_err(|_| {
        // Better the old one than none.
        if ran && let Err(e) = service::start() {
            say(&format!(
                "the host that was installed does not run now: {e}"
            ));
        }
    })
}

/// While the installed host is stopped.
fn replace(args: &InstallArgs) -> Result<String> {
    // First, while the old one is still as it was. Without it, an update could give clients
    // more rights than they had.
    let kept = if args.update {
        service::options()?
    } else {
        None
    };
    installed::make_folders()?;
    let folder = installed::keys_folder()?;
    if let Some(from) = &args.keys_from {
        if folder.join("host.key").try_exists()? {
            say("the installed host keeps the key and the clients that it has");
        } else {
            // The key last: without it, nothing was taken over yet.
            for name in ["clients", "host.key"] {
                let from = from.join(name);
                if from.try_exists()? {
                    fs::write(folder.join(name), fs::read(from)?)?;
                }
            }
        }
    }
    let keys = Keys::new(Some(folder.clone()))?;
    let key = keys.identity()?.fingerprint();
    let clients = keys.clients()?.len();
    let options = kept.unwrap_or_else(|| args.options(folder));
    let allow = !options.iter().any(|o| o == VIEW_ONLY || o == NO_PROMPTS);
    installed::install(options, env!("CARGO_PKG_VERSION"), allow)?;
    service::start()?;
    Ok(format!(
        "Remote Host is installed, and starts with Windows.\n\
         Its key is {key}.\n\
         Clients that may connect: {clients}.\n\
         The firewall of Windows was not changed."
    ))
}

pub fn uninstall(args: &UninstallArgs) -> Result<()> {
    if elsewhere()? {
        return Ok(());
    }
    let keep = "Remote Host will be removed. Do you want to delete its key and the list of \
                clients too? Then every client has to be approved again after another \
                installation.";
    let forget = if args.tell.tell && !args.forget {
        match tray::ask(keep)? {
            Some(answer) => answer,
            None => return Ok(()),
        }
    } else {
        args.forget
    };
    let result = installed::uninstall(forget).map_err(Into::into);
    args.tell.about(result.map(|()| {
        let rest = if forget {
            "Its key and the list of clients are gone too."
        } else {
            "Its key and the list of clients are still there, for another installation."
        };
        format!("Remote Host was removed. {rest}")
    }))
}

pub fn start(tell: &Tell) -> Result<()> {
    if elsewhere()? {
        return Ok(());
    }
    let result = service::start().map_err(Into::into).map(|new| {
        if new {
            "Remote Host runs now. Its icon is next to the clock.".into()
        } else {
            "Remote Host runs already. Its icon is next to the clock.".into()
        }
    });
    tell.about(result)
}
