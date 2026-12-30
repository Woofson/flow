//! The entry in the menu of programs, to start a program of ours without a terminal.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

const PICTURE: &[u8] = include_bytes!("../../../assets/RemoteIcon-256.png");

/// What people see there.
#[derive(Clone, Copy)]
pub struct Entry {
    /// The name of the files, and of the windows, so that the desktop finds the icon.
    pub(crate) file: &'static str,
    pub(crate) name: &'static str,
    about: &'static str,
}

pub const HOST: Entry = Entry {
    file: "remote-host",
    name: "Remote Host",
    about: "Let your other computers use this one",
};
pub const CLIENT: Entry = Entry {
    file: "remote-client",
    name: "Remote Client",
    about: "Use your other computers from this one",
};

fn files(what: Entry) -> io::Result<[PathBuf; 2]> {
    let set = |name| std::env::var_os(name).map(PathBuf::from);
    let folder = set("XDG_DATA_HOME").filter(|path| path.is_absolute());
    let home = || {
        Some(
            set("HOME")
                .filter(|p| p.is_absolute())?
                .join(".local/share"),
        )
    };
    let folder = folder
        .or_else(home)
        .ok_or_else(|| io::Error::other("there is no folder for programs"))?;
    Ok([
        folder.join(format!("applications/{}.desktop", what.file)),
        folder.join(format!("icons/hicolor/256x256/apps/{}.png", what.file)),
    ])
}

/// Adds the entry, or replaces it. It runs `program` with `options`. Returns where it is.
pub fn add(what: Entry, program: &Path, options: &[String]) -> io::Result<PathBuf> {
    let program = program
        .to_str()
        .ok_or_else(|| io::Error::other("the program has a name that is not text"))?;
    let [entry, picture] = files(what)?;
    for (path, bytes) in [
        (&picture, PICTURE),
        (&entry, text(what, program, options).as_bytes()),
    ] {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        fs::write(path, bytes)?;
    }
    Ok(entry)
}

/// Returns false if there was no entry.
pub fn remove(what: Entry) -> io::Result<bool> {
    let [entry, picture] = files(what)?;
    let mut found = false;
    for path in [entry, picture] {
        match fs::remove_file(path) {
            Ok(()) => found = true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(found)
}

fn text(what: Entry, program: &str, options: &[String]) -> String {
    let words = std::iter::once(program).chain(options.iter().map(String::as_str));
    let command: Vec<_> = words.map(quoted).collect();
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={}\n\
         Comment={}\n\
         Exec={}\n\
         Icon={}\n\
         Terminal=false\n\
         Categories=Network;RemoteAccess;\n",
        what.name,
        what.about,
        command.join(" "),
        what.file
    )
}

/// As the Desktop Entry Specification wants it: in quotes with some letters escaped, and
/// then once more, because it is a text in a file.
fn quoted(word: &str) -> String {
    let mut out = String::from("\"");
    for letter in word.chars() {
        match letter {
            '"' | '`' | '$' => out.extend(['\\', '\\', letter]),
            '\\' => out.push_str("\\\\\\\\"),
            '%' => out.push_str("%%"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            letter => out.push(letter),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strange_folders_do_not_change_the_command() {
        assert_eq!(quoted("/opt/my flow"), "\"/opt/my flow\"");
        assert_eq!(quoted("a\"$`b"), r#""a\\"\\$\\`b""#);
        assert_eq!(quoted("a\\b"), r#""a\\\\b""#);
        assert_eq!(quoted("100%f"), "\"100%%f\"");
        let text = text(
            CLIENT,
            "/a\nExec=evil",
            &["--listen".into(), "0.0.0.0:1".into()],
        );
        assert_eq!(text.lines().filter(|l| l.starts_with("Exec=")).count(), 1);
        assert!(text.contains("\"--listen\" \"0.0.0.0:1\"\n"));
    }
}
