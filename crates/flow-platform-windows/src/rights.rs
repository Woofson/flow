//! Who a part of the host runs as, and what it can reach.

use std::{ffi::c_void, io, mem::transmute};

use windows::{
    Win32::{
        Foundation::{E_ACCESSDENIED, HANDLE, HLOCAL, LocalFree},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                ConvertStringSidToSidW, SDDL_REVISION_1,
            },
            CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, DuplicateTokenEx, GetSidSubAuthority,
            GetSidSubAuthorityCount, GetTokenInformation, LOGON32_LOGON_SERVICE,
            LOGON32_PROVIDER_DEFAULT, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
            SID_AND_ATTRIBUTES, SecurityImpersonation, SetTokenInformation, TOKEN_ALL_ACCESS,
            TOKEN_ELEVATION, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL,
            TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenIntegrityLevel, TokenPrimary,
            TokenSessionId, TokenUIAccess, TokenUser, WRITE_RESTRICTED,
        },
        System::{
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
            RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken},
            SystemServices::{
                SE_GROUP_ENABLED, SE_GROUP_ENABLED_BY_DEFAULT, SE_GROUP_INTEGRITY,
                SE_GROUP_MANDATORY,
            },
            Threading::{
                GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    },
    core::{BOOL, HSTRING, Owned, PCWSTR, PWSTR, s, w},
};

/// Only the network part has this identity. It is from the range that Windows leaves to
/// programs: it refuses to add one that looks like a service. The numbers are the SHA-1 of
/// `REMOTEHOSTNETWORK`, so that nobody else has them by accident.
pub const NETWORK: &str = "S-1-9-2412933440-3290059495-2031553477-971676243-665454384";
/// The system itself.
pub const SYSTEM: &str = "S-1-5-18";
/// Where services that may write to nothing get their few exceptions from.
const WRITE_RESTRICTED_CODE: &str = "S-1-5-33";
const EVERYONE: &str = "S-1-1-0";
const LOW: &str = "S-1-16-4096";
/// A little more than the ordinary programs of a user, which can then not change a program
/// with this level. Windows gives it to programs with `TokenUIAccess` that it starts itself.
const ABOVE_USUAL: &str = "S-1-16-8208";

/// For errors that would not say what went wrong.
pub fn during(what: &str) -> impl Fn(io::Error) -> io::Error {
    move |e| io::Error::other(format!("cannot {what}: {e}"))
}

/// A name that Windows has for a user or a group.
struct Sid(PSID);

impl Sid {
    fn new(text: &str) -> io::Result<Self> {
        let mut sid = PSID::default();
        // SAFETY: `sid` is valid for writing, and the text ends in a zero.
        unsafe { ConvertStringSidToSidW(&HSTRING::from(text), &mut sid) }?;
        Ok(Self(sid))
    }
}

impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: Windows made it with `LocalAlloc`, and nobody uses it after this.
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

/// Who may do what with an object, from a text in Microsoft's language for that.
pub struct Access(PSECURITY_DESCRIPTOR);

impl Access {
    pub fn new(text: &str) -> io::Result<Self> {
        let mut access = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `access` is valid for writing, and the text ends in a zero.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(text),
                SDDL_REVISION_1,
                &mut access,
                None,
            )
        }?;
        Ok(Self(access))
    }

    /// For calls that create something. Not to be used after `self` is gone.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }

    pub(crate) fn raw(&self) -> PSECURITY_DESCRIPTOR {
        self.0
    }
}

impl Drop for Access {
    fn drop(&mut self) {
        // SAFETY: as for `Sid`.
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

/// The rights to start a program with.
pub struct Token(pub(crate) Owned<HANDLE>);

/// The user whose desktop is on the screen of this computer.
pub struct User {
    pub session: u32,
    /// Windows' name for the user.
    pub sid: String,
    token: Token,
}

impl User {
    /// `None` if nobody is signed in there. Works only for the system itself.
    pub fn at_the_screen() -> Option<Self> {
        // SAFETY: takes no pointers.
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        let mut token = HANDLE::default();
        // SAFETY: `token` is valid for writing. It is ours after this.
        let token = unsafe {
            WTSQueryUserToken(session, &mut token).ok()?;
            Token(Owned::new(token))
        };
        let sid = token.user().ok()?;
        Some(Self {
            session,
            sid,
            token,
        })
    }

    /// Where the screen of this computer is, whether somebody is signed in there or not.
    /// `None` for a moment while that changes.
    pub fn session_at_the_screen() -> Option<u32> {
        // SAFETY: takes no pointers.
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        (session != u32::MAX).then_some(session)
    }

    pub fn is(&self, other: &Self) -> bool {
        self.session == other.session && self.sid == other.sid
    }

    /// The rights of this user, who is no administrator until Windows has asked, and the
    /// permission to use the mouse and keyboard in windows of administrators.
    pub fn desktop_token(&self) -> io::Result<Token> {
        let token = self.token.copy()?;
        let on = 1_u32;
        // SAFETY: reads a number of the size that is given.
        unsafe {
            SetTokenInformation(
                *token.0,
                TokenUIAccess,
                (&raw const on).cast(),
                size_of_val(&on) as u32,
            )
        }?;
        // Without this, any program of the user could take over ours, and use the windows of
        // administrators through it.
        token
            .trust(ABOVE_USUAL)
            .map_err(during("protect it from other programs"))?;
        Ok(token)
    }
}

/// `LogonUserExExW`, which is in no header. From its page in Microsoft's documentation.
type Logon = unsafe extern "system" fn(
    user: PCWSTR,
    domain: PCWSTR,
    password: PCWSTR,
    kind: u32,
    provider: u32,
    groups: *const TOKEN_GROUPS,
    token: *mut HANDLE,
    logon_sid: *mut PSID,
    profile: *mut *mut c_void,
    profile_length: *mut u32,
    limits: *mut c_void,
) -> BOOL;

impl Token {
    /// For the network part: a service account with few rights, without all of its
    /// privileges, that can write nowhere. It can read what `NETWORK` may, besides what
    /// everybody can. Works only for the system itself.
    pub fn network() -> io::Result<Self> {
        let us = Sid::new(NETWORK)?;
        let entry = |sid: &Sid, attributes: i32| SID_AND_ATTRIBUTES {
            Sid: sid.0,
            Attributes: attributes as u32,
        };
        let groups = TOKEN_GROUPS {
            GroupCount: 1,
            Groups: [entry(
                &us,
                SE_GROUP_MANDATORY | SE_GROUP_ENABLED | SE_GROUP_ENABLED_BY_DEFAULT,
            )],
        };
        let mut token = HANDLE::default();
        // SAFETY: the name is a constant, and the function has this type, says its
        // documentation. What it does not need to tell may be null.
        let full = unsafe {
            let library = GetModuleHandleW(w!("advapi32.dll"))?;
            let logon = GetProcAddress(library, s!("LogonUserExExW"))
                .ok_or_else(|| io::Error::other("Windows has no LogonUserExExW"))?;
            let logon: Logon = transmute(logon);
            logon(
                w!("LocalService"),
                w!("NT AUTHORITY"),
                PCWSTR::null(),
                LOGON32_LOGON_SERVICE.0,
                LOGON32_PROVIDER_DEFAULT.0,
                &groups,
                &mut token,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
            .ok()
            .map_err(|e| during("sign in the service account")(e.into()))?;
            // This one may only be looked at.
            Self(Owned::new(token))
                .copy()
                .map_err(during("copy its rights"))?
        };

        // It can write only to what one of these may write to, as a service that Windows
        // calls "restricted".
        let others = [Sid::new(WRITE_RESTRICTED_CODE)?, Sid::new(EVERYONE)?];
        let writers = [us.0, others[0].0, others[1].0].map(|sid| SID_AND_ATTRIBUTES {
            Sid: sid,
            Attributes: 0,
        });
        let mut token = HANDLE::default();
        // SAFETY: all names outlive the call, and `token` is ours after it.
        let limited = unsafe {
            CreateRestrictedToken(
                *full.0,
                DISABLE_MAX_PRIVILEGE | WRITE_RESTRICTED,
                None,
                None,
                Some(&writers),
                &mut token,
            )
            .map_err(|e| during("take rights away")(e.into()))?;
            Self(Owned::new(token))
        };
        limited.trust(LOW).map_err(during("trust it less"))?;
        Ok(limited)
    }

    /// Programs can change only what Windows trusts as much as them, or less.
    fn trust(&self, level: &str) -> io::Result<()> {
        let level = Sid::new(level)?;
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: level.0,
                Attributes: SE_GROUP_INTEGRITY as u32,
            },
        };
        // SAFETY: the label has the size that is given, and outlives the call.
        unsafe {
            SetTokenInformation(
                *self.0,
                TokenIntegrityLevel,
                (&raw const label).cast(),
                size_of_val(&label) as u32,
            )
        }?;
        Ok(())
    }

    /// For the protected part: this same system, but in the session with the screen, and
    /// without its privileges. Works only for the system itself.
    pub fn system_in(session: u32) -> io::Result<Self> {
        let mut own = HANDLE::default();
        // SAFETY: `own` is valid for writing, and ours after it.
        let own = unsafe {
            OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own)?;
            Self(Owned::new(own))
        };
        let token = own.copy()?;
        let mut limited = HANDLE::default();
        // SAFETY: reads a number of the size that is given. `limited` is valid for writing,
        // and ours after it.
        unsafe {
            SetTokenInformation(
                *token.0,
                TokenSessionId,
                (&raw const session).cast(),
                size_of_val(&session) as u32,
            )?;
            let flags = DISABLE_MAX_PRIVILEGE;
            CreateRestrictedToken(*token.0, flags, None, None, None, &mut limited)?;
            Ok(Self(Owned::new(limited)))
        }
    }

    /// One that can be changed, and that programs can be started with.
    fn copy(&self) -> io::Result<Self> {
        let mut token = HANDLE::default();
        // SAFETY: `token` is valid for writing and ours after that.
        unsafe {
            DuplicateTokenEx(
                *self.0,
                TOKEN_ALL_ACCESS,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut token,
            )?;
            Ok(Self(Owned::new(token)))
        }
    }

    fn user(&self) -> io::Result<String> {
        let user = self.read(TokenUser)?;
        // SAFETY: Windows gives this structure for this question, and it is still there.
        unsafe { sid_text((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
    }

    /// In whole words of 64 bits, so that every structure of Windows fits.
    fn read(&self, what: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
        let mut size = 0;
        // SAFETY: without room, this only tells the size, and that is an error.
        let _ = unsafe { GetTokenInformation(*self.0, what, None, 0, &mut size) };
        let mut answer = vec![0_u64; (size as usize).div_ceil(8).max(1)];
        let room = size_of_val(&answer[..]) as u32;
        // SAFETY: `answer` has the size that is given.
        unsafe {
            GetTokenInformation(
                *self.0,
                what,
                Some(answer.as_mut_ptr().cast()),
                room,
                &mut size,
            )
        }?;
        Ok(answer)
    }
}

/// Whether this program runs as administrator, or as the system.
pub fn is_administrator() -> bool {
    let mut token = HANDLE::default();
    let mut answer = TOKEN_ELEVATION::default();
    let mut size = size_of_val(&answer) as u32;
    // SAFETY: `token` is valid for writing and ours after that. `answer` has the size that
    // is given.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let token = Owned::new(token);
        let place = Some((&raw mut answer).cast());
        GetTokenInformation(*token, TokenElevation, place, size, &mut size).is_ok()
            && answer.TokenIsElevated != 0
    }
}

/// Whether Windows trusts the program with the window in front more than this one, and so
/// takes no mouse and no keys from this one.
pub(crate) fn is_above_us_in_front() -> bool {
    let mut id = 0;
    // SAFETY: `id` is valid for writing. No window is fine too, and leaves it.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut id)) };
    if id == 0 {
        return false;
    }
    // SAFETY: takes no pointers. The handle is ours.
    let theirs = unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id).map(|process| Owned::new(process))
    };
    match theirs.and_then(|process| trust_in(*process)) {
        // SAFETY: takes no pointers. This handle needs no closing.
        Ok(theirs) => trust_in(unsafe { GetCurrentProcess() }).is_ok_and(|ours| theirs > ours),
        // It may also have ended just now.
        Err(e) => e.code() == E_ACCESSDENIED,
    }
}

/// How much Windows trusts a program: 8192 for ordinary ones, 12288 for administrators.
fn trust_in(process: HANDLE) -> windows::core::Result<u32> {
    let mut token = HANDLE::default();
    // SAFETY: `token` is valid for writing, and ours after that.
    let token = unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut token)?;
        Token(Owned::new(token))
    };
    let label = token.read(TokenIntegrityLevel)?;
    // SAFETY: Windows gives this structure for this question, and it is still there. Its
    // name always has one number, and the last one is the level.
    unsafe {
        let sid = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        let last = u32::from(*GetSidSubAuthorityCount(sid)).saturating_sub(1);
        Ok(*GetSidSubAuthority(sid, last))
    }
}

/// # Safety
///
/// `sid` has to be valid.
pub(crate) unsafe fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: `sid` is valid, says the caller. The text ends in a zero, and is freed after
    // it was copied.
    unsafe {
        ConvertSidToStringSidW(sid, &mut text)?;
        let copy = text.to_string();
        LocalFree(Some(HLOCAL(text.0.cast())));
        copy.map_err(io::Error::other)
    }
}
