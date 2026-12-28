//! Words on a command line, which Windows keeps as one text.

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
}
