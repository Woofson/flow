//! What is inside this program, with the licences. The build makes the list, see
//! `crates/licences/list.rs`.

use flow_draw::canvas::Letters;

include!(concat!(env!("OUT_DIR"), "/parts.rs"));

pub struct Part {
    pub name: &'static str,
    /// Empty if we do not know it.
    pub version: &'static str,
    pub licence: &'static str,
    /// Who made it, and where it is.
    about: &'static str,
    texts: &'static [usize],
}

impl Part {
    pub fn title(&self) -> String {
        format!("{} {}", self.name, self.version).trim_end().into()
    }

    /// Everything about it, in lines of this width.
    pub fn read(&self, letters: Letters<'_>, width: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let first = format!("Licence: {}\n{}", self.licence, self.about);
        let texts = self.texts.iter().filter_map(|at| TEXTS.get(*at).copied());
        for (at, text) in std::iter::once(first.as_str()).chain(texts).enumerate() {
            if at > 0 {
                lines.extend([String::new(), "_".repeat(24), String::new()]);
            }
            for line in text.lines() {
                wrap(line, letters, width, &mut lines);
            }
        }
        lines
    }
}

/// `Letters::wrap` cuts long text, but nothing may be missing here.
fn wrap(line: &str, letters: Letters<'_>, width: f32, lines: &mut Vec<String>) {
    const MOST: usize = 1000;
    let mut rest = line;
    loop {
        let end = rest.char_indices().nth(MOST).map(|(at, _)| at);
        // Between two words, if there are any.
        let end = end.map(|end| match rest[..end].rfind(' ') {
            Some(space) if space > 0 => space,
            _ => end,
        });
        let (now, later) = rest.split_at(end.unwrap_or(rest.len()));
        let wrapped = letters.wrap(now, width, usize::MAX);
        if wrapped.is_empty() {
            lines.push(String::new());
        }
        lines.extend(wrapped);
        if later.is_empty() {
            return;
        }
        rest = later;
    }
}

#[cfg(test)]
mod tests {
    use flow_draw::canvas::Fonts;

    use super::*;

    #[test]
    fn every_text_is_complete_and_fits() {
        let fonts = Fonts::new();
        let letters = fonts.words(12.0);
        let words = |text: &str| -> String { text.split_whitespace().collect() };
        for text in TEXTS {
            let mut lines = Vec::new();
            for line in text.lines() {
                wrap(line, letters, 500.0, &mut lines);
            }
            assert!(lines.iter().all(|line| letters.width(line) <= 500.0));
            assert_eq!(words(&lines.concat()), words(text));
        }
        for part in &PARTS {
            assert!(!part.texts.is_empty(), "{}", part.name);
            assert!(part.texts.iter().all(|at| *at < TEXTS.len()));
        }
        let mut lines = Vec::new();
        wrap(&"ø".repeat(2500), letters, 500.0, &mut lines);
        assert_eq!(lines.concat(), "ø".repeat(2500));
    }
}
