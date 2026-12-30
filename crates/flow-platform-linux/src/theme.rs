//! Whether the desktop is light or dark.

use std::{sync::mpsc, thread, time::Duration};

use zbus::{Connection, OwnedVariant};

/// Without an answer, windows are dark.
const PATIENCE: Duration = Duration::from_millis(300);
/// What the desktop answers. 1 is dark, and 0 is no wish.
const LIGHT: u32 = 2;

pub fn is_light() -> bool {
    let (answer, answers) = mpsc::channel();
    // A desktop that hangs must not keep the window from opening.
    let asked = thread::Builder::new().name("theme".into()).spawn(move || {
        let _ = answer.send(zbus::block_on(ask()));
    });
    asked.is_ok() && matches!(answers.recv_timeout(PATIENCE), Ok(Ok(LIGHT)))
}

async fn ask() -> zbus::Result<u32> {
    let bus = Connection::session().await?;
    let portal = "org.freedesktop.portal";
    let reply = bus
        .call_method(
            Some(format!("{portal}.Desktop")),
            "/org/freedesktop/portal/desktop",
            Some(format!("{portal}.Settings")),
            "ReadOne",
            &("org.freedesktop.appearance", "color-scheme"),
        )
        .await?;
    let value: OwnedVariant = reply.body().deserialize()?;
    u32::try_from(value)
}
