//! Ctrl+Alt+Del, which Windows takes from no ordinary program. A system service can ask for
//! it, but only if a setting allows that, and Windows does not say when it does not.
//!
//! The installer allows it for services. If somebody else has decided about the setting, that
//! stays, and clients are not offered Ctrl+Alt+Del if it forbids it.

/// Windows calls the values 0 to 3: nobody, services, programs for people with disabilities,
/// both.
const SERVICES: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Nothing,
    /// Remember that it is ours, and allow it for services.
    Allow,
    /// Put it back to what it was: not there.
    Remove,
    /// Somebody else has decided since then.
    Forget,
}

/// What to do about the setting. `ours` says that an installer of ours has made it.
fn step(there: Option<u32>, ours: bool, wanted: bool) -> Step {
    match there {
        None if wanted => Step::Allow,
        Some(SERVICES) if ours && !wanted => Step::Remove,
        Some(SERVICES) => Step::Nothing,
        _ if ours => Step::Forget,
        _ => Step::Nothing,
    }
}

#[cfg(windows)]
pub use system::{is_allowed, press, settle};

#[cfg(windows)]
mod system {
    use std::io;

    use windows::{
        Win32::System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        },
        core::{BOOL, s, w},
    };
    use windows_registry::{Key, LOCAL_MACHINE, Value};

    use super::{SERVICES, Step, step};

    const POLICIES: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";
    const SETTING: &str = "SoftwareSASGeneration";
    /// In our own place in the registry.
    const OURS: &str = "AllowedCtrlAltDel";
    /// Windows says this about a value or a key that is not there.
    const NOT_FOUND: windows::core::HRESULT = windows::core::HRESULT::from_win32(2);

    fn read(key: &Key, name: &str) -> io::Result<Option<Value>> {
        match key.get_value(name) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Something that is no number was not made by us, and allows nothing.
    fn number(value: Value) -> u32 {
        u32::try_from(value).unwrap_or(0)
    }

    /// Makes the setting fit. `own` is our own place in the registry, which has to stay as
    /// long as the setting is ours.
    pub fn settle(own: &Key, wanted: bool) -> io::Result<()> {
        settle_in(&LOCAL_MACHINE.create(POLICIES)?, own, wanted)
    }

    fn settle_in(policies: &Key, own: &Key, wanted: bool) -> io::Result<()> {
        let there = read(policies, SETTING)?.map(number);
        let ours = read(own, OURS)?.is_some();
        match step(there, ours, wanted) {
            Step::Nothing => {}
            Step::Allow => {
                // In this order: a setting that nobody remembers would stay for good.
                own.set_u32(OURS, 1)?;
                policies.set_u32(SETTING, SERVICES)?;
            }
            Step::Remove => {
                policies.remove_value(SETTING)?;
                own.remove_value(OURS)?;
            }
            Step::Forget => own.remove_value(OURS)?,
        }
        Ok(())
    }

    /// Whether Windows listens to a service that asks.
    pub fn is_allowed() -> bool {
        let policies = LOCAL_MACHINE.open(POLICIES).map_err(io::Error::from);
        let there = policies.and_then(|key| read(&key, SETTING));
        matches!(there, Ok(Some(value)) if number(value.clone()) & SERVICES != 0)
    }

    /// Does what Ctrl+Alt+Del does. Only for a system service.
    pub fn press() -> io::Result<()> {
        if !is_allowed() {
            let why = "Windows does not let services press Ctrl+Alt+Del here";
            return Err(io::Error::other(why));
        }
        // Not linked: some versions of Windows do not have this library.
        // SAFETY: the names end in a zero, and the library is never unloaded. The type is
        // the one from sas.h: VOID WINAPI SendSAS(BOOL AsUser).
        unsafe {
            let library = LoadLibraryExW(w!("sas.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
            let send = GetProcAddress(library, s!("SendSAS")).ok_or(io::ErrorKind::NotFound)?;
            let send: unsafe extern "system" fn(BOOL) = std::mem::transmute(send);
            send(false.into());
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use windows_registry::CURRENT_USER;

        use super::*;

        #[test]
        fn the_setting_comes_and_goes_with_the_host() {
            let place = format!(r"SOFTWARE\flow-test-{}", std::process::id());
            let policies = CURRENT_USER.create(format!(r"{place}\policies")).unwrap();
            let own = CURRENT_USER.create(format!(r"{place}\own")).unwrap();
            let now = || {
                let there = read(&policies, SETTING).unwrap().map(number);
                (there, read(&own, OURS).unwrap().is_some())
            };
            let settle = |wanted| settle_in(&policies, &own, wanted).unwrap();
            settle(false);
            assert_eq!(now(), (None, false));
            settle(true);
            settle(true);
            assert_eq!(now(), (Some(1), true));
            settle(false);
            assert_eq!(now(), (None, false));
            policies.set_string(SETTING, "1").unwrap();
            settle(true);
            settle(false);
            assert_eq!(policies.get_string(SETTING).unwrap(), "1");
            assert!(!now().1);
            CURRENT_USER.remove_tree(&place).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is there and whether it is ours after an installer or uninstaller has run.
    fn after((there, ours): (Option<u32>, bool), wanted: bool) -> (Option<u32>, bool) {
        match step(there, ours, wanted) {
            Step::Nothing => (there, ours),
            Step::Allow => (Some(SERVICES), true),
            Step::Remove => (None, false),
            Step::Forget => (there, false),
        }
    }

    #[test]
    fn it_is_put_back_only_if_it_is_ours() {
        let installed = after((None, false), true);
        assert_eq!(installed, (Some(1), true));
        assert_eq!(after(installed, true), installed);
        assert_eq!(after(installed, false), (None, false));
        assert_eq!(after((None, false), false), (None, false));
        // Somebody has removed it.
        assert_eq!(after((None, true), true), (Some(1), true));
        assert_eq!(after((None, true), false), (None, false));
    }

    #[test]
    fn what_somebody_else_has_decided_stays() {
        for value in 0..=4 {
            let there = Some(value);
            for wanted in [true, false] {
                assert_eq!(after((there, false), wanted), (there, false));
                if value != 1 {
                    assert_eq!(after((there, true), wanted), (there, false));
                }
            }
        }
    }
}
