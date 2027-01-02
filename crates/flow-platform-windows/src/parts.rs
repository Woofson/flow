//! Starts the parts of the installed host, and the pipes between them.
//!
//! The network part runs next to the manager and gets its pipes from there. The desktop
//! part is in the session of the user, and Windows hands nothing over between sessions, so
//! it opens pipes with names. Only the user can do that, and only the program that the
//! manager has started is accepted.

use std::{
    ffi::{OsString, c_void},
    fs::{File, OpenOptions},
    io,
    os::windows::{ffi::OsStrExt, io::AsRawHandle, io::FromRawHandle, io::OwnedHandle},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{
            DUPLICATE_SAME_ACCESS, DuplicateHandle, E_INVALIDARG, ERROR_PIPE_CONNECTED, HANDLE,
            HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_TIMEOUT,
        },
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
        System::{
            Console::{STD_ERROR_HANDLE, SetStdHandle},
            Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_UILIMIT,
                JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, NAMED_PIPE_MODE,
                PIPE_NOWAIT, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
                PIPE_WAIT, SetNamedPipeHandleState,
            },
            SystemServices::JOB_OBJECT_UILIMIT_ALL,
            Threading::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
                CreateProcessAsUserW, DETACHED_PROCESS, DeleteProcThreadAttributeList,
                EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess,
                InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResumeThread,
                STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, TerminateProcess,
                UpdateProcThreadAttribute, WaitForSingleObject,
            },
        },
    },
    core::{GUID, HSTRING, Owned, PCWSTR, PWSTR},
};

use crate::{
    quote::quoted,
    rights::{Access, Token, User, during},
};

/// Room for a large picture, so that whoever writes it can go on at once.
const ROOM: u32 = 1 << 20;

/// A program that the manager has started. Dropping it does not end it, unless it is the
/// network part.
pub struct Part {
    process: Owned<HANDLE>,
    id: u32,
    /// Windows ends everything in it when the last handle is gone, so also if the manager
    /// is killed.
    _job: Option<Owned<HANDLE>>,
}

// SAFETY: Windows lets every thread use the handles of a program.
unsafe impl Send for Part {}
// SAFETY: as above, also at the same time.
unsafe impl Sync for Part {}

impl Part {
    /// The part with the rights of the user, on their desktop. It finds its pipes itself.
    pub fn desktop(user: &User, options: &[OsString]) -> io::Result<Self> {
        let token = user.desktop_token()?;
        let mut block = std::ptr::null_mut();
        // SAFETY: `block` is valid for writing. It is freed after the program has a copy.
        unsafe { CreateEnvironmentBlock(&mut block, Some(*token.0), false) }?;
        let started = start(&token, options, Some(block), &[], None);
        // SAFETY: as above.
        let _ = unsafe { DestroyEnvironmentBlock(block) };
        started
    }

    /// The part with very few rights. It cannot start programs, and has these files as its
    /// input, which tells it the [`News`], its output and its messages for people.
    pub fn network(options: &[OsString], files: [&OwnedHandle; 3]) -> io::Result<Self> {
        let token = Token::network().map_err(during("limit its rights"))?;
        let files = files.map(|file| HANDLE(file.as_raw_handle()));
        start(&token, options, None, &files, Some(true))
    }

    /// The part with all rights, for what Windows shows only to the system itself. It
    /// cannot start programs, and finds its pipes itself.
    pub fn protected(session: u32, options: &[OsString]) -> io::Result<Self> {
        let token = Token::system_in(session).map_err(during("take its privileges away"))?;
        start(&token, options, None, &[], Some(false))
    }

    /// Hands a file over to it. Returns the number for [`given`].
    pub fn give(&self, file: &OwnedHandle) -> io::Result<usize> {
        let mut theirs = HANDLE::default();
        // SAFETY: both programs and the file are valid, and `theirs` is valid for writing.
        // It is of no use here.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                HANDLE(file.as_raw_handle()),
                *self.process,
                &mut theirs,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
        }?;
        Ok(theirs.0 as usize)
    }

    /// Whether it has ended by itself, and how.
    pub fn ended(&self) -> Option<u32> {
        self.wait(Duration::ZERO)
    }

    /// Waits until it has ended, but not longer than this.
    pub fn wait(&self, limit: Duration) -> Option<u32> {
        let mut code = 0;
        // SAFETY: the process is ours, and `code` is valid for writing.
        unsafe {
            if WaitForSingleObject(*self.process, limit.as_millis() as u32) == WAIT_TIMEOUT {
                return None;
            }
            let _ = GetExitCodeProcess(*self.process, &mut code);
        }
        Some(code)
    }

    pub fn kill(&self) {
        // SAFETY: the process is ours. It fails if that has ended already.
        let _ = unsafe { TerminateProcess(*self.process, 1) };
    }
}

/// What the manager tells the network part. The numbers are for [`given`]: what a part says,
/// and what it hears.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum News {
    /// The part that has the screen from now on.
    First(usize, usize),
    /// One that has it for a while.
    Other(usize, usize),
    /// Nobody is signed in, and clients may not do that.
    Nobody,
}

impl News {
    pub fn to_line(self) -> String {
        match self {
            Self::First(input, output) => format!("first {input} {output}"),
            Self::Other(input, output) => format!("other {input} {output}"),
            Self::Nobody => "nobody".into(),
        }
    }

    pub fn from_line(line: &str) -> Option<Self> {
        let words: Vec<_> = line.split(' ').collect();
        match words[..] {
            ["first", a, b] => Some(Self::First(a.parse().ok()?, b.parse().ok()?)),
            ["other", a, b] => Some(Self::Other(a.parse().ok()?, b.parse().ok()?)),
            ["nobody"] => Some(Self::Nobody),
            _ => None,
        }
    }
}

/// A file that the manager has given to this program. Every number only once.
pub fn given(number: usize) -> File {
    // SAFETY: the manager opened it for this program and nobody else has it. A number that
    // is not from there makes everything that is done with the file fail.
    unsafe { File::from_raw_handle(number as *mut c_void) }
}

/// Starts this same program with other rights. The first three files are its input, its
/// output and its messages, if there are any. `confined` says that it can start no
/// programs, and whether it can also use no windows.
fn start(
    token: &Token,
    options: &[OsString],
    environment: Option<*mut c_void>,
    files: &[HANDLE],
    confined: Option<bool>,
) -> io::Result<Part> {
    let program = std::env::current_exe()?;
    let mut line = quoted(&program.to_string_lossy());
    for option in options {
        line.push(' ');
        line.push_str(&quoted(&option.to_string_lossy()));
    }
    let mut line: Vec<u16> = line.encode_utf16().chain([0]).collect();
    let mut desktop: Vec<u16> = r"winsta0\default".encode_utf16().chain([0]).collect();

    let mut startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut flags = CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT;
    // Only these are handed over, whatever else could be.
    let mut list = Handles::default();
    if let [input, output, errors] = files {
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = *input;
        startup.StartupInfo.hStdOutput = *output;
        startup.StartupInfo.hStdError = *errors;
        startup.lpAttributeList = list.fill(files)?;
        flags |= EXTENDED_STARTUPINFO_PRESENT;
    } else {
        startup.StartupInfo.lpDesktop = PWSTR(desktop.as_mut_ptr());
    }
    // A terminal, even one that nobody sees, is a program that it may not start.
    flags |= if confined.is_some() {
        DETACHED_PROCESS
    } else {
        CREATE_NO_WINDOW
    };

    let folder = program.parent().unwrap_or(Path::new("\\"));
    let mut made = PROCESS_INFORMATION::default();
    // SAFETY: everything that is pointed to outlives the call, and has the size and the end
    // that the function wants. The process and the thread are ours after it.
    unsafe {
        CreateProcessAsUserW(
            Some(*token.0),
            &HSTRING::from(program.as_path()),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            !files.is_empty(),
            flags,
            environment.map(|block| block.cast_const()),
            &HSTRING::from(folder),
            (&raw const startup).cast(),
            &mut made,
        )
        .map_err(|e| during("start the program")(e.into()))?;
        let process = Owned::new(made.hProcess);
        let thread = Owned::new(made.hThread);
        // Before it does anything.
        let job = confined
            .map(|windows| confine(*process, windows).map_err(during("confine it")))
            .transpose();
        if job.is_err() {
            let _ = TerminateProcess(*process, 1);
        }
        let part = Part {
            process,
            id: made.dwProcessId,
            _job: job?,
        };
        ResumeThread(*thread);
        Ok(part)
    }
}

/// What Windows 10 knows of `JOB_OBJECT_UILIMIT_ALL`. It refuses all of them together with the
/// newest one, which is about typing in other scripts (measured on build 19045).
const WINDOWS_10_LIMITS: u32 = 0xff;

/// It can start no programs, and it ends when we do. It can also use no windows if
/// `no_windows` says so.
fn confine(process: HANDLE, no_windows: bool) -> io::Result<Owned<HANDLE>> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    let windows = |limits| JOBOBJECT_BASIC_UI_RESTRICTIONS {
        UIRestrictionsClass: JOB_OBJECT_UILIMIT(limits),
    };
    let (all, known) = (windows(JOB_OBJECT_UILIMIT_ALL), windows(WINDOWS_10_LIMITS));
    // SAFETY: both structures belong to the numbers next to them, and have that size.
    unsafe {
        let job = Owned::new(CreateJobObjectW(None, PCWSTR::null())?);
        SetInformationJobObject(
            *job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )?;
        if no_windows {
            let limit = |windows: &JOBOBJECT_BASIC_UI_RESTRICTIONS| {
                SetInformationJobObject(
                    *job,
                    JobObjectBasicUIRestrictions,
                    (&raw const *windows).cast(),
                    size_of_val(windows) as u32,
                )
            };
            match limit(&all) {
                Err(e) if e.code() == E_INVALIDARG => limit(&known)?,
                result => result?,
            }
        }
        AssignProcessToJobObject(*job, process)?;
        Ok(job)
    }
}

/// The list of handles that a new program gets.
#[derive(Default)]
struct Handles(Vec<u64>);

impl Handles {
    fn fill(&mut self, handles: &[HANDLE]) -> io::Result<LPPROC_THREAD_ATTRIBUTE_LIST> {
        let mut size = 0;
        // SAFETY: the first call only tells the size, which is an error. The list then has
        // that size, and `handles` outlives its use, because the caller keeps both.
        unsafe {
            for handle in handles {
                SetHandleInformation(*handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?;
            }
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
            let mut room = vec![0_u64; size.div_ceil(8)];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(room.as_mut_ptr().cast());
            InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)?;
            // Moving the list does not move what is in it.
            self.0 = room;
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(handles.as_ptr().cast()),
                size_of_val(handles),
                None,
                None,
            )?;
            Ok(list)
        }
    }
}

impl Drop for Handles {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            // SAFETY: it was set up, or Windows says so and does nothing.
            unsafe {
                DeleteProcThreadAttributeList(LPPROC_THREAD_ATTRIBUTE_LIST(
                    self.0.as_mut_ptr().cast(),
                ));
            }
        }
    }
}

/// What the pipes of the desktop part are for. The protected part has the same ones, and
/// asks nothing.
#[derive(Clone, Copy)]
enum Line {
    /// Pictures and sound, to the network part.
    Show,
    /// What clients want, from the network part.
    Orders,
    /// Lines for people, to the manager.
    Log,
    /// Questions to the manager, each with one answer.
    Ask,
    /// Ends when the desktop part should. A byte before that says that another part takes
    /// over the client.
    Life,
}

const LINES: [Line; 5] = [Line::Show, Line::Orders, Line::Log, Line::Ask, Line::Life];

fn path(name: &str, line: Line) -> String {
    format!(r"\\.\pipe\remote-host-{name}-{}", line as u8)
}

/// The manager's ends, before the desktop part is there.
pub struct Doors {
    pub name: String,
    ends: [OwnedHandle; 5],
}

/// The manager's ends of the pipes. The first two are for the network part.
pub struct Ends {
    pub show: OwnedHandle,
    pub orders: OwnedHandle,
    pub log: File,
    pub ask: File,
    pub life: OwnedHandle,
}

impl Doors {
    /// Only programs of this user, or of the system, can open them.
    pub fn new(user: &str) -> io::Result<Self> {
        // Nobody can guess it, and if somebody could, making the pipe would fail.
        let name = format!("{:032x}", GUID::new()?.to_u128());
        let access = Access::new(&format!("D:P(A;;GA;;;SY)(A;;GRGW;;;{user})"))?;
        let end = |line| end(&path(&name, line), &access);
        let ends = [
            end(LINES[0])?,
            end(LINES[1])?,
            end(LINES[2])?,
            end(LINES[3])?,
            end(LINES[4])?,
        ];
        Ok(Self { name, ends })
    }

    /// Waits until the desktop part has opened all of them.
    pub fn open(self, part: &Part, limit: Duration) -> io::Result<Ends> {
        let start = Instant::now();
        for end in &self.ends {
            let end = HANDLE(end.as_raw_handle());
            while !is_open(end, part)? {
                if let Some(code) = part.ended() {
                    let why = format!("it ended with code {code:#x} at its start");
                    return Err(io::Error::other(why));
                }
                if start.elapsed() > limit {
                    return Err(io::Error::other("it did not start in time"));
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        let [show, orders, log, ask, life] = self.ends;
        Ok(Ends {
            show,
            orders,
            log: log.into(),
            ask: ask.into(),
            life,
        })
    }
}

fn end(path: &str, access: &Access) -> io::Result<OwnedHandle> {
    let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS;
    // SAFETY: the name ends in a zero, and `access` outlives the call.
    let end = unsafe {
        CreateNamedPipeW(
            &HSTRING::from(path),
            // Pipes for only one direction do not let their mode be changed later.
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            mode,
            1,
            ROOM,
            ROOM,
            0,
            Some(&access.attributes()),
        )
    };
    if end.is_invalid() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: it is valid, and nobody else owns it.
    Ok(unsafe { OwnedHandle::from_raw_handle(end.0) })
}

/// Whether `part` has opened this pipe. Then it is an ordinary pipe that waits. An error if
/// somebody else has.
fn is_open(end: HANDLE, part: &Part) -> io::Result<bool> {
    let mut client = 0;
    let wait: NAMED_PIPE_MODE = PIPE_READMODE_BYTE | PIPE_WAIT;
    // SAFETY: `end` is a pipe, and `client` is valid for writing. Until it waits, the first
    // call comes back at once, and says this when there is a client.
    unsafe {
        match ConnectNamedPipe(end, None) {
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            _ => return Ok(false),
        }
        GetNamedPipeClientProcessId(end, &mut client)?;
        if client != part.id {
            return Err(io::Error::other("another program took a pipe of ours"));
        }
        SetNamedPipeHandleState(end, Some(&wait), None, None)?;
    }
    Ok(true)
}

/// The desktop part's ends of the pipes.
pub struct Lines {
    pub show: File,
    pub orders: File,
    pub ask: File,
    pub life: File,
}

impl Lines {
    /// Opens them. What this program tells people goes to the manager from now on.
    pub fn open(name: &str) -> io::Result<Self> {
        let open = |line, read, write| {
            let mut options = OpenOptions::new();
            options.read(read).write(write).open(path(name, line))
        };
        let log = open(Line::Log, false, true)?;
        let lines = Self {
            show: open(Line::Show, false, true)?,
            orders: open(Line::Orders, true, false)?,
            ask: open(Line::Ask, true, true)?,
            life: open(Line::Life, true, false)?,
        };
        // SAFETY: the file stays open until the program ends, because it is forgotten here.
        unsafe { SetStdHandle(STD_ERROR_HANDLE, HANDLE(log.as_raw_handle())) }?;
        std::mem::forget(log);
        Ok(lines)
    }
}

/// Whether two paths are the same, as Windows sees them.
pub fn same_path(one: &Path, other: &Path) -> bool {
    let small = |path: &Path| {
        let text: Vec<u16> = path.as_os_str().encode_wide().collect();
        String::from_utf16_lossy(&text).to_lowercase()
    };
    small(one) == small(other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn news_come_through_and_nonsense_does_not() {
        for news in [News::First(1, 20), News::Other(300, 4), News::Nobody] {
            assert_eq!(News::from_line(&news.to_line()), Some(news));
        }
        for line in [
            "",
            "first",
            "first 1",
            "first 1 2 3",
            "other 1 x",
            "first -1 2",
            "nobody 1",
        ] {
            assert_eq!(News::from_line(line), None, "{line}");
        }
    }
}
