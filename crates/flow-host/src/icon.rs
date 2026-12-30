//! The icon of the host, which runs as a program of its own. Whatever happens to it, the
//! host goes on.

use std::{
    error::Error,
    io::{self, BufRead, BufReader, Read, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use flow_core::tray::{Choice, Status};

use crate::{
    say,
    system::{self, tray},
};

/// Longer lines are no lines of ours.
const LONGEST: u64 = 1000;
/// The window has ended with an error, which nobody has seen.
pub const NO_WINDOW: &str =
    "it has stopped; try \"remote-host pair\" in a terminal, which says why";
/// It takes the icon away by itself in this time. Windows would keep a dead one.
const PATIENCE: Duration = Duration::from_secs(1);

pub struct Icon {
    program: Child,
    /// To the thread that tells the program. `None` while this ends.
    news: Option<Sender<Status>>,
    choices: Receiver<Choice>,
}

impl Icon {
    pub fn start(settings: Option<&Path>, listen: SocketAddr) -> io::Result<Self> {
        let mut command = Command::new(std::env::current_exe()?);
        command.arg("tray").arg("--listen").arg(listen.to_string());
        if let Some(settings) = settings {
            command.arg("--settings").arg(settings);
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        tray::keep_apart(&mut command);
        let mut program = command.spawn()?;
        let (send, choices) = mpsc::channel();
        if let Some(output) = program.stdout.take() {
            let mut lines = lines(output);
            thread::Builder::new().name("icon".into()).spawn(move || {
                while lines(Choice::from_line).is_some_and(|c| send.send(c).is_ok()) {}
            })?;
        }
        let (news, inbox) = mpsc::channel();
        if let Some(input) = program.stdin.take() {
            thread::Builder::new()
                .name("icon-news".into())
                .spawn(move || tell(input, &inbox))?;
        }
        Ok(Self {
            news: Some(news),
            program,
            choices,
        })
    }

    /// Never waits, whatever the program does.
    pub fn show(&self, status: Status) {
        if let Some(news) = &self.news {
            // If this fails, the program is gone, and that was said already.
            let _ = news.send(status);
        }
    }

    /// What the user has picked from the menu, if anything.
    pub fn choice(&self) -> Option<Choice> {
        self.choices.try_recv().ok()
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        // It ends when it hears nothing more.
        self.news = None;
        let start = Instant::now();
        while start.elapsed() < PATIENCE {
            if !matches!(self.program.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

/// Tells the program everything new until there is nothing more to come. A program that
/// hangs holds up only this thread.
fn tell(mut input: impl Write, news: &Receiver<Status>) {
    for status in news {
        if writeln!(input, "{}", status.to_line()).is_err() {
            return say("the icon is gone");
        }
    }
}

/// Gives the next line that `read` understands, and nothing at the end.
fn lines<T>(input: impl Read) -> impl FnMut(fn(&str) -> Option<T>) -> Option<T> {
    let mut input = BufReader::new(input);
    move |read| {
        loop {
            let mut line = String::new();
            match input.by_ref().take(LONGEST).read_line(&mut line) {
                Ok(0) | Err(_) => return None,
                Ok(_) => {}
            }
            if let Some(found) = read(line.trim_end_matches(['\r', '\n'])) {
                return Some(found);
            }
        }
    }
}

/// Runs in the program of the icon. Returns when the host is gone.
pub fn run(settings: Option<PathBuf>, listen: Option<SocketAddr>) -> Result<(), Box<dyn Error>> {
    let open = Arc::new(AtomicBool::new(false));
    let mut news = lines(io::stdin());
    let choose = move |choice: Choice| {
        if choice == Choice::Pair {
            return pair(settings.clone(), listen, &open);
        }
        // If the host is gone, so is this program soon.
        let mut output = io::stdout();
        let _ = writeln!(output, "{}", choice.to_line()).and_then(|()| output.flush());
    };
    tray::run(move || news(Status::from_line), choose)
        .map_err(|e| format!("the icon cannot be shown: {e}").into())
}

/// Opens the window for pairing, if there is none. Never waits: on an installed host, Windows
/// asks the user first.
fn pair(settings: Option<PathBuf>, listen: Option<SocketAddr>, open: &Arc<AtomicBool>) {
    if open.swap(true, Ordering::Relaxed) {
        return;
    }
    let done = open.clone();
    let started = thread::Builder::new()
        .name("pairing".into())
        .spawn(move || {
            let mut options = vec!["pair".into(), "--window".into()];
            if let Some(settings) = settings {
                options.extend(["--settings".into(), settings.into_os_string()]);
            }
            if let Some(listen) = listen {
                options.extend(["--listen".into(), listen.to_string().into()]);
            }
            if let Err(e) = system::open_window(&options) {
                let _ = tray::tell(
                    system::menu::HOST,
                    &format!("The window for pairing cannot be opened: {e}"),
                );
            }
            done.store(false, Ordering::Relaxed);
        });
    if started.is_err() {
        open.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_hears_everything_until_the_end() {
        let (send, news) = mpsc::channel();
        send.send(Status::connected("laptop")).unwrap();
        send.send(Status::Waiting).unwrap();
        drop(send);
        let mut heard = Vec::new();
        tell(&mut heard, &news);
        assert_eq!(heard, b"connected laptop\nwaiting\n");
    }

    #[test]
    fn strange_lines_are_left_out() {
        let long = "x".repeat(5000);
        let text = format!("nonsense\n{long}\ndisconnect\r\n\n\u{0}\nstop\ndisco");
        let mut next = lines(text.as_bytes());
        let mut next = || next(Choice::from_line);
        assert_eq!(next(), Some(Choice::Disconnect));
        assert_eq!(next(), Some(Choice::Stop));
        assert_eq!(next(), None);
        let mut broken = lines(&b"\xff\xfe\nstop\n"[..]);
        assert_eq!(broken(Choice::from_line), None);
    }
}
