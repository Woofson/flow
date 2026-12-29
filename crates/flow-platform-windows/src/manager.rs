//! What the desktop part of the installed host asks the manager for, because it needs
//! rights that it does not have. One line for a question, and one for the answer.

use std::{
    fs::File,
    io::{self, Read, Write},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::Duration,
};

use flow_core::display::DisplayMode;

use crate::Error;

/// Longer lines are no lines of ours.
const LONGEST: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Question {
    /// Switch the virtual display on, in this mode.
    On(DisplayMode),
    Off,
    /// Make it the only screen, while only the system itself can do that.
    Only(DisplayMode),
    /// Windows shows something that only the system itself can see. Asked again and again
    /// while it does.
    Protected,
    /// Somebody signed in from far away, and now the computer is locked, so that nobody has
    /// to do that any more.
    Locked,
    /// Do what Ctrl+Alt+Del does.
    CtrlAltDel,
    /// The user wants the host to stop.
    Stop,
    /// Nothing. It only shows that the desktop part still works.
    Alive,
}

impl Question {
    fn to_line(self) -> String {
        match self {
            Self::On(mode) => format!("on {mode}"),
            Self::Off => "off".into(),
            Self::Only(mode) => format!("only {mode}"),
            Self::Protected => "protected".into(),
            Self::Locked => "locked".into(),
            Self::CtrlAltDel => "ctrl-alt-del".into(),
            Self::Stop => "stop".into(),
            Self::Alive => "alive".into(),
        }
    }

    fn from_line(line: &str) -> Option<Self> {
        match line {
            "off" => Some(Self::Off),
            "stop" => Some(Self::Stop),
            "alive" => Some(Self::Alive),
            "protected" => Some(Self::Protected),
            "locked" => Some(Self::Locked),
            "ctrl-alt-del" => Some(Self::CtrlAltDel),
            _ => {
                let (what, mode) = line.split_once(' ')?;
                match what {
                    "on" => mode.parse().ok().map(Self::On),
                    "only" => mode.parse().ok().map(Self::Only),
                    _ => None,
                }
            }
        }
    }
}

/// Leads from the desktop part to the manager.
#[derive(Clone)]
pub struct Manager(Arc<Mutex<File>>);

impl Manager {
    pub fn new(pipe: File) -> Self {
        Self(Arc::new(Mutex::new(pipe)))
    }

    /// Waits for the answer.
    pub fn ask(&self, question: Question) -> Result<(), Error> {
        let mut pipe = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        say(&mut *pipe, &question.to_line())?;
        match hear(&mut *pipe)?.as_deref() {
            Some("ok") => Ok(()),
            Some(why) => Err(Error::Manager(why.to_owned())),
            None => Err(Error::Manager("the manager of the host is gone".into())),
        }
    }
}

/// Counts what the desktop part does, so that somebody notices if it hangs.
static BEATS: AtomicU32 = AtomicU32::new(0);
/// How often to look at them, and how often without a new one before that means something.
/// Nothing that it does in between takes that long. Not a time, because a computer that
/// sleeps does nothing either.
const LOOK: Duration = Duration::from_secs(1);
const LOOKS: u32 = 15;

/// To be called again and again by the thread that has the screen.
pub fn beat() {
    BEATS.fetch_add(1, Ordering::Relaxed);
}

impl Manager {
    /// Tells the manager regularly that this program works, as long as somebody calls
    /// [`beat`].
    pub fn show_life(&self) -> io::Result<()> {
        let manager = self.clone();
        thread::Builder::new().name("beat".into()).spawn(move || {
            let (mut last, mut without) = (None, 0);
            loop {
                thread::sleep(LOOK);
                let beats = BEATS.load(Ordering::Relaxed);
                without = if last.replace(beats) == Some(beats) {
                    without + 1
                } else {
                    0
                };
                if without < LOOKS && manager.ask(Question::Alive).is_err() {
                    return;
                }
            }
        })?;
        Ok(())
    }
}

/// Ends this program if nobody calls [`beat`] any more. For the protected part, which has
/// nothing to put back.
pub fn end_if_it_hangs(looks: u32) -> io::Result<()> {
    thread::Builder::new().name("beat".into()).spawn(move || {
        let (mut last, mut without) = (None, 0);
        while without < looks {
            thread::sleep(LOOK);
            let beats = BEATS.load(Ordering::Relaxed);
            without = if last.replace(beats) == Some(beats) {
                without + 1
            } else {
                0
            };
        }
        std::process::exit(1);
    })?;
    Ok(())
}

/// Runs in the manager: answers questions until the desktop part is gone. That may be any
/// program of the user by now, so it can ask for nothing else.
pub fn answer<T: Read + Write>(
    pipe: &mut T,
    mut work: impl FnMut(Question) -> Result<(), Error>,
) -> io::Result<()> {
    while let Some(line) = hear(pipe)? {
        let Some(question) = Question::from_line(&line) else {
            return Err(io::Error::other("the desktop part is confused"));
        };
        match work(question) {
            Ok(()) => say(pipe, "ok")?,
            Err(why) => say(pipe, &why.to_string())?,
        }
    }
    Ok(())
}

fn say(pipe: &mut impl Write, line: &str) -> io::Result<()> {
    let line = line.replace(char::is_control, " ");
    let mut end = line.len().min(LONGEST - 1);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    pipe.write_all(format!("{}\n", &line[..end]).as_bytes())
}

/// The next line, or `None` at the end. Byte by byte, because lines are rare and short.
fn hear(pipe: &mut impl Read) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    loop {
        let mut byte = [0];
        match pipe.read(&mut byte) {
            Ok(0) => return Ok(None),
            Ok(_) if byte[0] == b'\n' => {
                return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
            }
            Ok(_) if line.len() >= LONGEST => return Err(io::Error::other("a line is too long")),
            Ok(_) => line.push(byte[0]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(None),
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Reads from one place and writes to another.
    struct Both(Cursor<Vec<u8>>, Vec<u8>);

    impl Read for Both {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            self.0.read(bytes)
        }
    }

    impl Write for Both {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.1.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn talk(text: &[u8]) -> (Vec<Question>, String, bool) {
        let mut pipe = Both(Cursor::new(text.to_vec()), Vec::new());
        let mut heard = Vec::new();
        let result = answer(&mut pipe, |question| {
            heard.push(question);
            match question {
                Question::Off => Err(Error::Manager("two\nlines".repeat(200))),
                _ => Ok(()),
            }
        });
        (heard, String::from_utf8(pipe.1).unwrap(), result.is_ok())
    }

    #[test]
    fn questions_get_one_answer_each() {
        let mode = DisplayMode::new(1920, 1080, 60).unwrap();
        for question in [
            Question::On(mode),
            Question::Off,
            Question::Only(mode),
            Question::Protected,
            Question::Locked,
            Question::CtrlAltDel,
            Question::Stop,
            Question::Alive,
        ] {
            assert_eq!(Question::from_line(&question.to_line()), Some(question));
        }
        let (heard, answers, fine) = talk(b"on 1920x1080@60\noff\nstop\n");
        assert_eq!(heard, [Question::On(mode), Question::Off, Question::Stop]);
        assert!(fine);
        let answers: Vec<_> = answers.lines().collect();
        assert_eq!((answers[0], answers[2], answers.len()), ("ok", "ok", 3));
        assert!(answers[1].starts_with("two lines") && answers[1].len() < LONGEST);
    }

    #[test]
    fn nonsense_ends_the_talk() {
        for text in [
            &b"on 99999999x1@1\n"[..],
            b"on\n",
            b"\n",
            b"off \n",
            b"\xff\xfe\n",
            b"start C:\\evil.exe\n",
            &[b'x'; 5000],
        ] {
            let (heard, answers, fine) = talk(text);
            assert!(heard.is_empty() && answers.is_empty() && !fine);
        }
        // Half a line at the end is nothing.
        assert_eq!(talk(b"stop\nof").0, [Question::Stop]);
    }
}
