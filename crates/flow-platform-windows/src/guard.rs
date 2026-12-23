//! A helper process that cleans up when the host ends without doing so.
//!
//! The host holds one end of a pipe. Windows closes it when the host ends in any
//! way, even a hard kill, and the helper then sees the end of its input. A host
//! that has cleaned up itself says so first.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
};

use crate::Error;

const DONE: &[u8] = b"done\n";
const READY: &str = "ready";

// From the Windows documentation, "Process Creation Flags".
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct Guard {
    child: Child,
}

impl Guard {
    /// Starts the helper and waits until it is watching.
    pub fn start(mut command: Command) -> Result<Self, Error> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Its own console, so that Ctrl+C or a closed window does not end it too.
        let flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
        // Whatever started us may end all our processes at once. Leaving that
        // group is not always allowed.
        let child = command
            .creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB)
            .spawn()
            .or_else(|_| command.creation_flags(flags).spawn())?;
        let mut guard = Self { child };
        let mut line = String::new();
        if let Some(output) = guard.child.stdout.take() {
            BufReader::new(output.take(16)).read_line(&mut line)?;
        }
        if line.trim_end() != READY {
            return Err(Error::Guard);
        }
        Ok(guard)
    }

    /// Tells the helper that there is nothing left to clean up.
    pub fn dismiss(&mut self) {
        if let Some(mut input) = self.child.stdin.take()
            && input.write_all(DONE).is_ok()
        {
            drop(input);
            let _ = self.child.wait();
        }
    }
}

/// Runs in the helper. Returns true if the host ended without cleaning up.
pub fn host_was_lost() -> Result<bool, Error> {
    let mut output = io::stdout();
    writeln!(output, "{READY}")?;
    output.flush()?;
    let mut said = Vec::new();
    // A broken pipe also means that the host is gone.
    let _ = io::stdin().take(16).read_to_end(&mut said);
    Ok(said != DONE)
}
