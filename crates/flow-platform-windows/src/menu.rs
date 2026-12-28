//! The entry in the Start menu, to start the host without a terminal.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use windows::{
    Win32::{
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            IPersistFile,
        },
        UI::{
            Shell::{IShellLinkDataList, IShellLinkW, SLDF_RUNAS_USER, ShellLink},
            WindowsAndMessaging::SW_SHOWMINNOACTIVE,
        },
    },
    core::{HSTRING, Interface, w},
};

use crate::{private_files::settings_folder, quote::quoted};

const PICTURE: &[u8] = include_bytes!("../../../assets/flow-256.png");

/// The entry, and its picture.
fn files() -> io::Result<[PathBuf; 2]> {
    let settings = settings_folder();
    let missing = || io::Error::other("there is no folder for programs");
    let settings = settings.ok_or_else(missing)?;
    let programs = settings
        .with_file_name("Microsoft")
        .join(r"Windows\Start Menu\Programs");
    Ok([
        programs.join("Remote Flow Host.lnk"),
        settings.join("host.ico"),
    ])
}

/// Adds the entry, or replaces it. It runs `program` with `options` and administrator
/// rights, for which Windows asks the user each time. Returns where it is.
pub fn add(program: &Path, options: &[String]) -> io::Result<PathBuf> {
    let [entry, picture] = files()?;
    for path in [&picture, &entry] {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
    }
    fs::write(&picture, picture_file())?;
    let options: Vec<_> = options.iter().map(|word| quoted(word)).collect();
    // SAFETY: COM is ready on this thread before it is used, and stays so until the program
    // ends, which is soon. All texts outlive the calls.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(program))?;
        link.SetArguments(&HSTRING::from(options.join(" ")))?;
        link.SetDescription(w!("Let your other computers use this one"))?;
        link.SetIconLocation(&HSTRING::from(picture.as_path()), 0)?;
        // The terminal window is there for a moment, until the host closes it.
        link.SetShowCmd(SW_SHOWMINNOACTIVE)?;
        let data: IShellLinkDataList = link.cast()?;
        data.SetFlags(data.GetFlags()? | SLDF_RUNAS_USER.0 as u32)?;
        let file: IPersistFile = link.cast()?;
        file.Save(&HSTRING::from(entry.as_path()), true)?;
    }
    Ok(entry)
}

/// Returns false if there was no entry.
pub fn remove() -> io::Result<bool> {
    let mut found = false;
    for path in files()? {
        match fs::remove_file(path) {
            Ok(()) => found = true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(found)
}

/// An icon file with one picture, which is a PNG file with 256 times 256 pixels.
fn picture_file() -> Vec<u8> {
    const START: u32 = 6 + 16;
    // Nothing, an icon, and one of them.
    let mut file: Vec<u8> = [0_u16, 1, 1].iter().flat_map(|n| n.to_le_bytes()).collect();
    // Zero means 256 pixels. Then no list of colours, and nothing.
    file.extend([0, 0, 0, 0]);
    // One layer with 32 bits per pixel.
    file.extend([1_u16, 32].iter().flat_map(|n| n.to_le_bytes()));
    let places = [PICTURE.len() as u32, START];
    file.extend(places.iter().flat_map(|n| n.to_le_bytes()));
    file.extend(PICTURE);
    file
}
