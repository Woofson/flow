//! Words on a command line, which Windows keeps as one text.

#[cfg(windows)]
use std::{ffi::OsString, io, os::windows::ffi::OsStringExt};

#[cfg(windows)]
use windows::{
    Win32::{
        Foundation::{HLOCAL, LocalFree},
        UI::Shell::CommandLineToArgvW,
    },
    core::HSTRING,
};

/// As "Parsing C++ command-line arguments" in Microsoft's documentation wants it.
pub fn quoted(word: &str) -> String {
    let mut out = String::from("\"");
    let mut slashes = 0;
    for letter in word.chars() {
        if letter == '"' {
            // Those before a quote count double, and the quote needs one of its own.
            out.extend(std::iter::repeat_n('\\', slashes + 1));
        }
        slashes = if letter == '\\' { slashes + 1 } else { 0 };
        out.push(letter);
    }
    out.extend(std::iter::repeat_n('\\', slashes));
    out.push('"');
    out
}

/// The words again, as Windows itself takes the text apart. The first one is the program.
#[cfg(windows)]
pub fn words(line: &std::ffi::OsStr) -> io::Result<Vec<OsString>> {
    // Windows would answer with the name of this program.
    if line.is_empty() {
        return Ok(Vec::new());
    }
    let mut count = 0;
    // SAFETY: the text ends in a zero, and `count` is valid for writing. Windows returns that
    // many texts that end in a zero, in one piece of memory that is ours to free.
    unsafe {
        let list = CommandLineToArgvW(&HSTRING::from(line), &mut count);
        if list.is_null() {
            return Err(io::Error::last_os_error());
        }
        let words = (0..count as usize)
            .map(|i| OsString::from_wide((*list.add(i)).as_wide()))
            .collect();
        LocalFree(Some(HLOCAL(list.cast())));
        Ok(words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_stay_whole() {
        assert_eq!(quoted(r"C:\my flow"), r#""C:\my flow""#);
        assert_eq!(quoted(r"C:\my flow\"), r#""C:\my flow\\""#);
        assert_eq!(quoted(r#"a" --evil"#), r#""a\" --evil""#);
        assert_eq!(quoted(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(quoted(""), r#""""#);
    }

    #[cfg(windows)]
    #[test]
    fn words_come_apart_again() {
        let all = [
            r"C:\Program Files\a.exe",
            "service",
            "",
            r"C:\my flow\",
            r#"a\"b"#,
        ];
        let line = all.map(quoted).join(" ");
        assert_eq!(words(line.as_ref()).unwrap(), all);
        let line = r#""C:\Program Files\a.exe" service --lock on"#;
        let all = [r"C:\Program Files\a.exe", "service", "--lock", "on"];
        assert_eq!(words(line.as_ref()).unwrap(), all);
        assert!(words("".as_ref()).unwrap().is_empty());
    }
}
