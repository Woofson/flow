//! What the user has chosen for this client, whatever the machine is.

use std::{
    fs,
    io::{self, Write},
    path::Path,
    time::Duration,
};

use winit::event::MouseButton;

use crate::system;

const FILE: &str = "settings";
const HAND_OVER: &str = "hand-over";
const TITLE_BAR: &str = "title-bar";

/// How the host gets the mouse and keyboard again, after the user has taken them back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HandOver {
    Click,
    #[default]
    DoubleClick,
    /// Only with the toolbar, which always works.
    Toolbar,
}

impl HandOver {
    pub const ALL: [Self; 3] = [Self::Click, Self::DoubleClick, Self::Toolbar];

    fn name(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::DoubleClick => "double-click",
            Self::Toolbar => "toolbar",
        }
    }

    /// What to do now, for people.
    pub fn explain(self) -> &'static str {
        match self {
            Self::Click => "Click in the window to use the host's mouse and keyboard again",
            Self::DoubleClick => {
                "Double-click in the window to use the host's mouse and keyboard again"
            }
            Self::Toolbar => {
                "Click the pointer in the toolbar to use the host's mouse and keyboard again"
            }
        }
    }
}

/// Whether windows have a title bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TitleBar {
    /// If the desktop gives them one.
    #[default]
    Desktop,
    /// We draw it ourselves, except above the picture of a host, which has the toolbar.
    Always,
    Never,
}

impl TitleBar {
    pub const ALL: [Self; 3] = [Self::Desktop, Self::Always, Self::Never];

    fn name(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Always => "always",
            Self::Never => "never",
        }
    }
}

/// What the user has chosen. Without a file, or with one that nobody understands, it is
/// the usual.
pub fn hand_over(folder: &Path) -> HandOver {
    let value = read(folder, HAND_OVER);
    let mut all = HandOver::ALL.into_iter();
    all.find(|way| way.name() == value).unwrap_or_default()
}

pub fn keep_hand_over(folder: &Path, way: HandOver) -> io::Result<()> {
    keep(folder, HAND_OVER, way.name())
}

pub fn title_bar(folder: &Path) -> TitleBar {
    let value = read(folder, TITLE_BAR);
    let mut all = TitleBar::ALL.into_iter();
    let found = all.find(|bar| system::TITLE_BARS && bar.name() == value);
    found.unwrap_or_default()
}

pub fn keep_title_bar(folder: &Path, bar: TitleBar) -> io::Result<()> {
    keep(folder, TITLE_BAR, bar.name())
}

/// The value with this name, or nothing.
fn read(folder: &Path, name: &str) -> String {
    let text = fs::read_to_string(folder.join(FILE)).unwrap_or_default();
    let mut values = text.lines().filter_map(|line| line.split_once('='));
    let value = values.find(|(other, _)| *other == name);
    value.map_or_else(String::new, |(_, value)| value.trim().into())
}

/// Each line has a name and a value. Those of newer versions stay.
fn keep(folder: &Path, name: &str, value: &str) -> io::Result<()> {
    let file = folder.join(FILE);
    let old = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let ours = |line: &&str| line.split_once('=').is_some_and(|(n, _)| n == name);
    let mut text = String::new();
    for line in old.lines().filter(|line| !ours(line)) {
        text += line;
        text.push('\n');
    }
    text += &format!("{name}={value}\n");
    // Another program may read it at any time.
    let new = folder.join("settings.new");
    let _ = fs::remove_file(&new);
    let mut out = system::create_private_file(&new)?;
    out.write_all(text.as_bytes())?;
    out.sync_all()?;
    drop(out);
    fs::rename(new, file)
}

/// As on most desktops.
const DOUBLE: Duration = Duration::from_millis(500);
/// How far apart the two halves of a double click can be, in pixels.
const STILL: f64 = 8.0;

/// What a click in the picture means, while the user has the mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meaning {
    /// The host gets the mouse and keyboard.
    HandOver,
    /// The user seems to want that, but it needs something else.
    Explain,
    Nothing,
}

/// Finds out whether clicks in the picture hand over the mouse.
#[derive(Default)]
pub struct Clicks {
    last: Option<(Duration, MouseButton, (f64, f64))>,
}

impl Clicks {
    pub fn click(
        &mut self,
        way: HandOver,
        button: MouseButton,
        at: (f64, f64),
        scale: f64,
        now: Duration,
    ) -> Meaning {
        let last = self.last.replace((now, button, at));
        let meaning = match (way, last) {
            (HandOver::Click, _) => Meaning::HandOver,
            (HandOver::Toolbar, _) => Meaning::Explain,
            // One click alone can be an accident.
            (HandOver::DoubleClick, None) => Meaning::Nothing,
            (HandOver::DoubleClick, Some((before, other, place))) => {
                let far = (at.0 - place.0).hypot(at.1 - place.1);
                let fast = now.saturating_sub(before) < DOUBLE;
                if fast && other == button && far < STILL * scale.max(1.0) {
                    Meaning::HandOver
                } else {
                    Meaning::Explain
                }
            }
        };
        if meaning == Meaning::HandOver {
            self.last = None;
        }
        meaning
    }

    /// The next click is the first one.
    pub fn forget(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: MouseButton = MouseButton::Left;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn the_choice_is_remembered_and_the_rest_stays() {
        let folder = std::env::temp_dir().join(format!("remote-settings-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        assert_eq!(hand_over(&folder), HandOver::DoubleClick);
        for way in HandOver::ALL {
            keep_hand_over(&folder, way).unwrap();
            assert_eq!(hand_over(&folder), way);
        }
        let file = folder.join(FILE);
        fs::write(&file, "new=thing\nhand-over=telepathy\nnonsense").unwrap();
        assert_eq!(hand_over(&folder), HandOver::DoubleClick);
        keep_hand_over(&folder, HandOver::Click).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(text, "new=thing\nnonsense\nhand-over=click\n");
        fs::write(&file, [0xff, 0xfe, 0]).unwrap();
        assert_eq!(hand_over(&folder), HandOver::DoubleClick);
        // Somebody else's file is not thrown away.
        assert!(keep_hand_over(&folder, HandOver::Click).is_err());
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn with_only_the_toolbar_no_click_hands_over() {
        let mut clicks = Clicks::default();
        for n in 0..1000 {
            let button = [LEFT, MouseButton::Right, MouseButton::Middle][n % 3];
            let now = ms(n as u64 / 2 * 7);
            let meaning = clicks.click(HandOver::Toolbar, button, (5.0, 5.0), 1.0, now);
            assert_eq!(meaning, Meaning::Explain);
        }
    }

    #[test]
    fn only_a_real_double_click_counts_as_one() {
        let way = HandOver::DoubleClick;
        let second = |button, at, now, scale| {
            let mut clicks = Clicks::default();
            let first = clicks.click(way, LEFT, (100.0, 100.0), scale, ms(1000));
            assert_eq!(first, Meaning::Nothing);
            clicks.click(way, button, at, scale, ms(now))
        };
        let near = (103.0, 104.0);
        assert_eq!(second(LEFT, near, 1200, 1.0), Meaning::HandOver);
        assert_eq!(second(LEFT, near, 1500, 1.0), Meaning::Explain);
        assert_eq!(second(LEFT, (112.0, 100.0), 1200, 1.0), Meaning::Explain);
        assert_eq!(second(LEFT, (112.0, 100.0), 1200, 2.0), Meaning::HandOver);
        assert_eq!(
            second(MouseButton::Right, near, 1200, 1.0),
            Meaning::Explain
        );

        // A slow click can be the first half of the next double click.
        let mut clicks = Clicks::default();
        let mut click = |now| clicks.click(way, LEFT, near, 1.0, ms(now));
        assert_eq!(click(0), Meaning::Nothing);
        assert_eq!(click(900), Meaning::Explain);
        assert_eq!(click(1100), Meaning::HandOver);
        assert_eq!(click(1200), Meaning::Nothing);
    }

    #[test]
    fn one_click_is_enough_if_the_user_wants_that() {
        let mut clicks = Clicks::default();
        let meaning = clicks.click(HandOver::Click, LEFT, (0.0, 0.0), 1.0, ms(0));
        assert_eq!(meaning, Meaning::HandOver);
    }

    #[test]
    fn title_bars_are_remembered_beside_the_rest() {
        let folder = std::env::temp_dir().join(format!("remote-title-bar-{}", std::process::id()));
        system::create_private_folder(&folder).unwrap();
        assert_eq!(title_bar(&folder), TitleBar::Desktop);
        keep_hand_over(&folder, HandOver::Toolbar).unwrap();
        for bar in TitleBar::ALL {
            keep_title_bar(&folder, bar).unwrap();
            // Windows gives every window one, whatever the file says.
            let counts = if system::TITLE_BARS {
                bar
            } else {
                TitleBar::Desktop
            };
            assert_eq!(title_bar(&folder), counts);
            assert_eq!(hand_over(&folder), HandOver::Toolbar);
        }
        fs::write(folder.join(FILE), "title-bar=pink\n").unwrap();
        assert_eq!(title_bar(&folder), TitleBar::Desktop);
        fs::remove_dir_all(&folder).unwrap();
    }
}
