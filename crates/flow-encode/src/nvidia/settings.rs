//! Asks the driver on Windows for settings that suit this program. They are the ones in
//! NVIDIA's control panel, only for this program.
//!
//! Numbers and layouts are from `nvapi.h`, `nvapi_interface.h` and
//! `NvApiDriverSettings.h` in <https://github.com/NVIDIA/nvapi>. The driver checks the
//! size of each struct, which is part of its version.

use std::{
    ffi::{CStr, c_char, c_void},
    mem::transmute_copy,
    ptr,
};

use libloading::{
    Library,
    os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library as WindowsLibrary},
};

use super::Error;

const PROFILE_NAME: &str = "Remote Host";
/// `NVDRS_CURRENT_PROFILE_LOCATION`: not inherited from the settings for all programs.
const IN_THIS_PROFILE: u32 = 0;
/// `NVAPI_EXECUTABLE_NOT_FOUND`, `NVAPI_PROFILE_NOT_FOUND`, `NVAPI_SETTING_NOT_FOUND`.
const NO_PROGRAM: Status = -166;
const NO_PROFILE: Status = -163;
const NO_SETTING: Status = -160;

const TEXT: usize = 2048;

type Status = i32;
type Text = [u16; TEXT];
type Handle = *mut c_void;

/// `NVDRS_PROFILE_V1`.
#[repr(C)]
struct Profile {
    version: u32,
    name: Text,
    cards: u32,
    predefined: u32,
    programs: u32,
    settings: u32,
}

/// `NVDRS_APPLICATION_V4`.
#[repr(C)]
struct Program {
    version: u32,
    predefined: u32,
    name: Text,
    friendly_name: Text,
    launcher: Text,
    file_in_folder: Text,
    flags: u32,
    command_line: Text,
}

/// `NVDRS_SETTING_V1`. The values are unions there, of which we use the numbers.
#[repr(C)]
struct Setting {
    version: u32,
    name: Text,
    id: u32,
    kind: u32,
    location: u32,
    is_predefined: u32,
    has_predefined: u32,
    predefined: u32,
    _rest_of_predefined: [u32; 1024],
    current: u32,
    _rest_of_current: [u32; 1024],
}

const _: () = {
    assert!(size_of::<Profile>() == 4116);
    assert!(size_of::<Program>() == 20492);
    assert!(size_of::<Setting>() == 12320);
};

/// `MAKE_NVAPI_VERSION`.
const fn version<T>(number: u32) -> u32 {
    size_of::<T>() as u32 | number << 16
}

impl Profile {
    fn new(name: &str) -> Self {
        Self {
            version: version::<Self>(1),
            name: text(name),
            cards: 0,
            predefined: 0,
            programs: 0,
            settings: 0,
        }
    }
}

impl Program {
    fn new(name: &str) -> Self {
        Self {
            version: version::<Self>(4),
            predefined: 0,
            name: text(name),
            friendly_name: text(""),
            launcher: text(""),
            file_in_folder: text(""),
            flags: 0,
            command_line: text(""),
        }
    }
}

impl Setting {
    fn new(id: u32, value: u32) -> Self {
        Self {
            version: version::<Self>(1),
            name: text(""),
            id,
            kind: 0,
            location: 0,
            is_predefined: 0,
            has_predefined: 0,
            predefined: 0,
            _rest_of_predefined: [0; 1024],
            current: value,
            _rest_of_current: [0; 1024],
        }
    }
}

/// Cut off if it is too long, and always with a zero at the end.
fn text(from: &str) -> Text {
    let mut text = [0; TEXT];
    let letters = text[..TEXT - 1].iter_mut().zip(from.encode_utf16());
    letters.for_each(|(to, letter)| *to = letter);
    text
}

type Query = unsafe extern "C" fn(u32) -> *const c_void;

struct Driver {
    query: Query,
    session: Handle,
    _library: Library,
}

/// Calls a function of the driver, given its number and the types of its arguments.
macro_rules! call {
    ($driver:expr, $number:literal ( $($arg:expr => $type:ty),* $(,)? )) => {{
        let number: u32 = $number;
        let function = ($driver.query)(number);
        if function.is_null() {
            return Err(Error::Missing(format!("function {number:#x}")));
        }
        let function: unsafe extern "C" fn($($type),*) -> Status = transmute_copy(&function);
        function($($arg),*)
    }};
}

/// A setting that this program can ask for.
#[derive(Clone, Copy, Debug)]
pub enum Wish {
    /// With little to do, the card saves power, and then each frame takes more than twice
    /// as long. This keeps it awake while the program uses it.
    FullSpeed,
    /// Hands pictures from Vulkan to Windows through DXGI. Otherwise, Windows copies each
    /// of them into its desktop first, and they are visible later.
    ThroughDxgi,
}

impl Wish {
    fn id_and_value(self) -> (u32, u32) {
        match self {
            // `PREFERRED_PSTATE_ID` and `PREFERRED_PSTATE_PREFER_MAX`.
            Self::FullSpeed => (0x1057_eb71, 1),
            // `OGL_CPL_PREFER_DXPRESENT_ID` and `OGL_CPL_PREFER_DXPRESENT_PREFER_ENABLED`.
            Self::ThroughDxgi => (0x20d6_90f8, 1),
        }
    }
}

/// Asks the driver for these settings. Has to be called before this program uses the card.
/// The driver remembers them, by the name of the program's file.
///
/// Leaves alone what the user has chosen for this program. Returns whether anything was
/// changed. If the driver refuses one setting, the others are still made.
pub fn ask_driver(wishes: &[Wish]) -> Result<bool, Error> {
    let program = std::env::current_exe().ok();
    let name = program
        .as_deref()
        .and_then(|path| path.file_name()?.to_str());
    let strange = || Error::Settings("look for this program", "it has a strange name".into());
    let program = name.ok_or_else(strange)?;
    let driver = Driver::open()?;
    let known = driver.profile_of(program)?;
    let profile = match known {
        Some(profile) => profile,
        None => driver.make_profile(program)?,
    };
    // Our profile may have the settings already, for another program. This one still has to
    // be saved then.
    let mut changed = known.is_none();
    let mut result = Ok(());
    for wish in wishes {
        match driver.grant(profile, *wish) {
            Ok(new) => changed |= new,
            Err(e) => result = result.and(Err(e)),
        }
    }
    if changed {
        // SAFETY: `NvAPI_DRS_SaveSettings`. The session is open.
        let saved = unsafe { call!(driver, 0xfcbc_7e14(driver.session => Handle)) };
        driver.check("save its settings", saved)?;
    }
    result.map(|()| changed)
}

impl Driver {
    fn open() -> Result<Self, Error> {
        let missing = |e: libloading::Error| Error::Missing(e.to_string());
        // Only from the system folder, as for the encoder.
        // SAFETY: loading the driver's library runs only its own start-up code.
        let library =
            unsafe { WindowsLibrary::load_with_flags("nvapi64.dll", LOAD_LIBRARY_SEARCH_SYSTEM32) };
        let library = Library::from(library.map_err(missing)?);
        // SAFETY: this is the type of the only function that the library exports by name.
        let query = unsafe {
            *library
                .get::<Query>(b"nvapi_QueryInterface\0")
                .map_err(missing)?
        };
        let mut driver = Self {
            query,
            session: ptr::null_mut(),
            _library: library,
        };
        // SAFETY: `NvAPI_Initialize`, `NvAPI_DRS_CreateSession` and
        // `NvAPI_DRS_LoadSettings`, in the order that they need.
        unsafe {
            let status = call!(driver, 0x0150_e828());
            driver.check("start", status)?;
            let status = call!(driver, 0x0694_d52e(&raw mut driver.session => *mut Handle));
            driver.check("open its settings", status)?;
            let status = call!(driver, 0x375d_bd6b(driver.session => Handle));
            driver.check("read its settings", status)?;
        }
        Ok(driver)
    }

    /// The profile that has settings for this program, if there is one.
    fn profile_of(&self, program: &str) -> Result<Option<Handle>, Error> {
        let (mut name, mut found) = (text(program), Program::new(""));
        let mut profile = ptr::null_mut();
        // SAFETY: `NvAPI_DRS_FindApplicationByName`. The session is open, and the rest is
        // valid for writing and has the right layout.
        let status = unsafe {
            call!(self, 0xeee5_66b2(
                self.session => Handle, name.as_mut_ptr() => *mut u16,
                &raw mut profile => *mut Handle, &raw mut found => *mut Program,
            ))
        };
        if status == NO_PROGRAM {
            return Ok(None);
        }
        self.check("look for this program", status)?;
        Ok(Some(profile))
    }

    fn make_profile(&self, program: &str) -> Result<Handle, Error> {
        let (mut name, mut about) = (text(PROFILE_NAME), Profile::new(PROFILE_NAME));
        let mut program = Program::new(program);
        let mut profile = ptr::null_mut();
        // SAFETY: `NvAPI_DRS_FindProfileByName`, `NvAPI_DRS_CreateProfile` and
        // `NvAPI_DRS_CreateApplication`. As above.
        unsafe {
            let status = call!(self, 0x7e4a_9a0b(
                self.session => Handle, name.as_mut_ptr() => *mut u16,
                &raw mut profile => *mut Handle,
            ));
            if status == NO_PROFILE {
                let status = call!(self, 0xcc17_6068(
                    self.session => Handle, &raw mut about => *mut Profile,
                    &raw mut profile => *mut Handle,
                ));
                self.check("make a profile", status)?;
            } else {
                self.check("look for our profile", status)?;
            }
            let status = call!(self, 0x4347_a9de(
                self.session => Handle, profile => Handle, &raw mut program => *mut Program,
            ));
            self.check("add this program", status)?;
        }
        Ok(profile)
    }

    /// Returns false if this profile itself says something about it already, whatever
    /// that is.
    fn grant(&self, profile: Handle, wish: Wish) -> Result<bool, Error> {
        let (id, value) = wish.id_and_value();
        let mut setting = Setting::new(id, 0);
        // SAFETY: `NvAPI_DRS_GetSetting`. As above.
        let status = unsafe {
            call!(self, 0x73bf_8338(
                self.session => Handle, profile => Handle, id => u32,
                &raw mut setting => *mut Setting,
            ))
        };
        if status != NO_SETTING {
            self.check("read a setting", status)?;
            if setting.location == IN_THIS_PROFILE {
                return Ok(false);
            }
        }
        let mut setting = Setting::new(id, value);
        // SAFETY: `NvAPI_DRS_SetSetting`. The session is open, the profile belongs to it, and
        // the struct has the layout that its version says.
        let status = unsafe {
            call!(self, 0x577d_d202(
                self.session => Handle, profile => Handle, &raw mut setting => *mut Setting,
            ))
        };
        self.check("change a setting", status)?;
        Ok(true)
    }

    fn check(&self, what: &'static str, status: Status) -> Result<(), Error> {
        if status == 0 {
            return Ok(());
        }
        let mut why: [c_char; 64] = [0; 64];
        // SAFETY: `NvAPI_GetErrorMessage`, which writes at most 64 bytes with a zero at the
        // end. If it writes nothing, the text is empty.
        let why = unsafe {
            call!(self, 0x6c2d_048c(status => Status, why.as_mut_ptr() => *mut c_char));
            CStr::from_ptr(why.as_ptr())
        };
        let why = format!("{} ({status})", why.to_string_lossy());
        Err(Error::Settings(what, why))
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        if self.session.is_null() {
            return;
        }
        let close = || -> Result<Status, Error> {
            // SAFETY: `NvAPI_DRS_DestroySession`. The session is open and not used again.
            Ok(unsafe { call!(self, 0xdad9_cff8(self.session => Handle)) })
        };
        let _ = close();
    }
}
