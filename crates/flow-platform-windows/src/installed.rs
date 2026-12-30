//! Where the installed host lives, and how it gets there and away again.

use std::{
    ffi::OsString,
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    ptr,
    sync::{Mutex, PoisonError},
};

use windows::{
    Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::{
            Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW},
            DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, OWNER_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        },
        Storage::FileSystem::CreateDirectoryW,
        System::{
            Com::CoTaskMemFree,
            SystemInformation::GetLocalTime,
            Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject},
        },
        UI::{
            Shell::{
                FOLDERID_CommonPrograms, FOLDERID_ProgramData, FOLDERID_ProgramFiles,
                FOLDERID_System, KF_FLAG_DEFAULT, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
                SHGetKnownFolderPath, ShellExecuteExW,
            },
            WindowsAndMessaging::SW_SHOWMINNOACTIVE,
        },
    },
    core::{BOOL, GUID, HSTRING, Owned, PCWSTR, w},
};
use windows_registry::LOCAL_MACHINE;

use crate::{
    ctrl_alt_del, menu, parts,
    quote::quoted,
    rights::{self, Access, NETWORK, SYSTEM},
    service,
};

const NAME: &str = "Remote Host";
const PROGRAM: &str = "remote-host.exe";
const OLD_PROGRAM: &str = "remote-host.old.exe";
const PICTURE: &str = "remote-host.ico";
const ENTRY: &str = "Remote Host.lnk";
/// Where Windows looks for programs that can be uninstalled.
const LISTED: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\RemoteHost";
/// Two of these at most.
const LONGEST_LOG: u64 = 1 << 20;
// From the Windows documentation, "Process Creation Flags".
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const ADMINISTRATORS: &str = "S-1-5-32-544";

/// One of the folders that Windows has. Not from the environment, which users can change.
fn known(folder: &GUID) -> io::Result<PathBuf> {
    // SAFETY: the text is ours after the call, and is freed after it was copied.
    unsafe {
        let text = SHGetKnownFolderPath(folder, KF_FLAG_DEFAULT, None)?;
        let copy = text.to_string();
        CoTaskMemFree(Some(text.0.cast()));
        Ok(copy.map_err(io::Error::other)?.into())
    }
}

/// Only administrators can change anything here.
fn program_folder() -> io::Result<PathBuf> {
    Ok(known(&FOLDERID_ProgramFiles)?.join(NAME))
}

/// Only administrators and the system can even look into this one.
pub fn data_folder() -> io::Result<PathBuf> {
    Ok(known(&FOLDERID_ProgramData)?.join(NAME))
}

/// The network part can read this one too.
pub fn keys_folder() -> io::Result<PathBuf> {
    Ok(data_folder()?.join("keys"))
}

/// Whether this program is the installed one.
pub fn is_this() -> bool {
    let program = std::env::current_exe().ok();
    program
        .as_deref()
        .and_then(Path::parent)
        .is_some_and(|here| program_folder().is_ok_and(|folder| parts::same_path(&folder, here)))
}

/// Makes the folders for the key and for what the manager writes down.
pub fn make_folders() -> io::Result<()> {
    let ours = |flags: &str| {
        format!("O:BAD:PAI(A;{flags};FA;;;{SYSTEM})(A;{flags};FA;;;{ADMINISTRATORS})")
    };
    protect(&data_folder()?, &ours("OICI"))?;
    let readable = |flags| format!("{}(A;{flags};FRFX;;;{NETWORK})", ours(flags));
    let keys = keys_folder()?;
    protect(&keys, &readable("OICI"))?;
    // New files get this from the folder. These may be from another version.
    for name in ["host.key", "clients"] {
        let file = keys.join(name);
        if file.try_exists()? {
            restrict(&HSTRING::from(file.as_path()), &Access::new(&readable(""))?)?;
        }
    }
    Ok(())
}

/// Makes a folder that only those in `access` can use.
fn protect(folder: &Path, access: &str) -> io::Result<()> {
    let access = Access::new(access)?;
    let name = HSTRING::from(folder);
    if !folder.try_exists()? {
        // SAFETY: the name ends in a zero, and `access` outlives the call.
        return Ok(unsafe { CreateDirectoryW(&name, Some(&access.attributes())) }?);
    }
    // Any user can make folders in this place. What is in theirs cannot be trusted.
    let metadata = fs::symlink_metadata(folder)?;
    let owner = owner(&name)?;
    if !metadata.is_dir() || ![SYSTEM, ADMINISTRATORS].contains(&owner.as_str()) {
        return Err(io::Error::other(format!(
            "{} belongs to somebody else; look at what is in it, and delete it",
            folder.display()
        )));
    }
    restrict(&name, &access)
}

/// Lets only those in `access` use a file or a folder that is there.
fn restrict(name: &HSTRING, access: &Access) -> io::Result<()> {
    let (mut list, mut there, mut usual) = (ptr::null_mut(), BOOL(0), BOOL(0));
    // SAFETY: everything is valid for writing. `list` points into `access`, which outlives
    // its use.
    unsafe {
        GetSecurityDescriptorDacl(access.raw(), &mut there, &mut list, &mut usual)?;
        SetNamedSecurityInfoW(
            name,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(list),
            None,
        )
        .ok()?;
    }
    Ok(())
}

fn owner(name: &HSTRING) -> io::Result<String> {
    let (mut owner, mut all) = (PSID::default(), PSECURITY_DESCRIPTOR::default());
    // SAFETY: both are valid for writing. `owner` points into `all`, which is freed last.
    unsafe {
        GetNamedSecurityInfoW(
            name,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            &mut all,
        )
        .ok()?;
        let text = rights::sid_text(owner);
        LocalFree(Some(HLOCAL(all.0)));
        text
    }
}

/// Copies this program to its place, and makes it start with Windows. `options` are for the
/// manager. The folders and the key are there already. `allow` says whether clients should be
/// able to use Ctrl+Alt+Del.
pub fn install(options: Vec<OsString>, version: &str, allow: bool) -> io::Result<()> {
    let folder = program_folder()?;
    fs::create_dir_all(&folder)?;
    let program = folder.join(PROGRAM);
    if !is_this() {
        let new = program.with_extension("new");
        fs::copy(std::env::current_exe()?, &new)?;
        // Windows lets programs that run be renamed, but not be replaced.
        let old = folder.join(OLD_PROGRAM);
        let _ = fs::remove_file(&old);
        if program.try_exists()? {
            fs::rename(&program, &old)?;
        }
        if let Err(e) = fs::rename(&new, &program) {
            let _ = fs::rename(&old, &program);
            return Err(e);
        }
        let _ = fs::remove_file(&old);
    }
    let picture = folder.join(PICTURE);
    fs::write(&picture, menu::picture_file())?;
    service::register(program.clone(), options)?;
    menu::link(
        menu::HOST,
        &known(&FOLDERID_CommonPrograms)?.join(ENTRY),
        &program,
        &["start".into(), "--tell".into()],
        &picture,
        true,
    )?;

    let text = |path: &Path| path.to_string_lossy().into_owned();
    let program = text(&program);
    let size = fs::metadata(&program)?.len() / 1024;
    let list = LOCAL_MACHINE.create(LISTED)?;
    list.set_string("DisplayName", NAME)?;
    list.set_string("DisplayVersion", version)?;
    list.set_string("DisplayIcon", text(&picture))?;
    list.set_string("InstallLocation", text(&folder))?;
    list.set_string(
        "UninstallString",
        format!("{} uninstall --tell", quoted(&program)),
    )?;
    list.set_u32("EstimatedSize", u32::try_from(size).unwrap_or(u32::MAX))?;
    list.set_u32("NoModify", 1)?;
    list.set_u32("NoRepair", 1)?;
    ctrl_alt_del::settle(&list, allow)
}

/// Takes everything away again, as far as it is there. The key and the clients stay,
/// unless `forget`. This program may be the installed one, and is deleted when it ends.
pub fn uninstall(forget: bool) -> io::Result<()> {
    service::stop()?;
    service::remove()?;
    gone(fs::remove_file(
        known(&FOLDERID_CommonPrograms)?.join(ENTRY),
    ))?;
    if let Ok(list) = LOCAL_MACHINE.options().read().write().open(LISTED) {
        ctrl_alt_del::settle(&list, false)?;
        LOCAL_MACHINE.remove_tree(LISTED)?;
    }
    let data = data_folder()?;
    for name in [LOG, OLD_LOG, "display.lock", "display.on"] {
        gone(fs::remove_file(data.join(name)))?;
    }
    if forget {
        gone(fs::remove_dir_all(keys_folder()?))?;
    }
    // It stays if there is a key in it.
    let _ = fs::remove_dir(&data);

    let folder = program_folder()?;
    for name in [PICTURE, OLD_PROGRAM, "remote-host.new"] {
        gone(fs::remove_file(folder.join(name)))?;
    }
    let program = folder.join(PROGRAM);
    if !program.try_exists()? {
        return gone(fs::remove_dir(&folder));
    }
    // It cannot delete itself while it runs. The names are ours, so nothing in them means
    // something to the command.
    let system = known(&FOLDERID_System)?;
    let mut line = String::from("/d /c for /l %i in (1,1,60) do ");
    let _ = write!(
        line,
        r#"(del /f /q "{}" & rmdir "{}" & if not exist "{}" (exit) else ping -n 2 127.0.0.1)"#,
        program.display(),
        folder.display(),
        folder.display()
    );
    Command::new(system.join("cmd.exe"))
        .raw_arg(line)
        .current_dir(&system)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    Ok(())
}

fn gone(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Runs this program again with the same options as administrator, for which Windows asks
/// the user. Returns how that went.
pub fn again_as_administrator() -> io::Result<u32> {
    as_administrator(&std::env::args().skip(1).collect::<Vec<_>>())
}

/// The same with other options.
pub fn as_administrator(options: &[String]) -> io::Result<u32> {
    let program = HSTRING::from(std::env::current_exe()?.as_path());
    let options: Vec<_> = options.iter().map(|word| quoted(word)).collect();
    let options = HSTRING::from(options.join(" "));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(program.as_ptr()),
        lpParameters: PCWSTR(options.as_ptr()),
        nShow: SW_SHOWMINNOACTIVE.0,
        ..Default::default()
    };
    let mut code = 1;
    // SAFETY: the texts outlive the call, and the process is ours after it.
    unsafe {
        ShellExecuteExW(&mut info)?;
        let process = Owned::new(info.hProcess);
        WaitForSingleObject(*process, INFINITE);
        GetExitCodeProcess(*process, &mut code)?;
    }
    Ok(code)
}

const LOG: &str = "host.log";
const OLD_LOG: &str = "host.old.log";

/// What the parts say, for people who want to know what happened.
pub struct Log(Mutex<Option<File>>);

impl Log {
    pub fn new() -> Self {
        Self(Mutex::new(None))
    }

    /// Adds a line with the time. There is nobody to tell if this fails.
    pub fn say(&self, line: &str) {
        let mut file = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = add(&mut file, line);
    }
}

impl Default for Log {
    fn default() -> Self {
        Self::new()
    }
}

fn add(file: &mut Option<File>, line: &str) -> io::Result<()> {
    let folder = data_folder()?;
    if file
        .as_ref()
        .is_some_and(|file| file.metadata().is_ok_and(|m| m.len() > LONGEST_LOG))
    {
        *file = None;
        fs::rename(folder.join(LOG), folder.join(OLD_LOG))?;
    }
    let open = || {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(folder.join(LOG))
    };
    let file = match file {
        Some(file) => file,
        None => file.insert(open()?),
    };
    // SAFETY: takes no pointers.
    let now = unsafe { GetLocalTime() };
    let line = line.replace(char::is_control, " ");
    let text = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} {line}\r\n",
        now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond, now.wMilliseconds
    );
    file.write_all(text.as_bytes())
}
