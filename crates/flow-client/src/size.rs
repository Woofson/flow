//! Which size the host's screen should have: it follows the window, unless the user wants
//! something else.

use std::{error::Error, fs, path::Path, time::Duration};

use flow_core::display::DisplayMode;
use flow_decode::Item;

use crate::say;

/// While somebody drags the edge of the window, its size changes all the time.
const SETTLED: Duration = Duration::from_millis(500);
/// Desktops are no use in smaller sizes.
const LEAST: (u32, u32) = (800, 600);
const MOST: u32 = 8192;
/// A size that comes later than this is not the answer to a choice.
const ANSWER: Duration = Duration::from_secs(5);

pub const SIZES: [(u32, u32, &str); 7] = [
    (1280, 720, "720p"),
    (1920, 1080, "1080p"),
    (1920, 1200, ""),
    (2560, 1440, "1440p"),
    (3440, 1440, "Ultrawide"),
    (3840, 2160, "4K"),
    (5120, 1440, "Super ultrawide"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Choice {
    #[default]
    Window,
    Monitor,
    Size(u32, u32),
    /// From the command line, with its refresh rate.
    Given(DisplayMode),
}

impl Choice {
    /// `None` if the window has no size, because it is minimised. The refresh rate is that
    /// of the monitor.
    pub fn mode(self, window: (u32, u32), monitor: DisplayMode) -> Option<DisplayMode> {
        let new = |width, height| DisplayMode::new(width, height, monitor.refresh_hz()).ok();
        match self {
            Self::Window if window.0 == 0 || window.1 == 0 => None,
            Self::Window => new(
                window.0.clamp(LEAST.0, MOST) & !1,
                window.1.clamp(LEAST.1, MOST) & !1,
            ),
            Self::Monitor => Some(monitor),
            Self::Size(width, height) => new(width, height),
            Self::Given(mode) => Some(mode),
        }
    }

    fn size(self) -> Option<(u32, u32)> {
        match self {
            Self::Window | Self::Monitor => None,
            Self::Size(width, height) => Some((width, height)),
            Self::Given(mode) => Some((mode.width(), mode.height())),
        }
    }

    pub fn write(self) -> String {
        match self.size() {
            Some((width, height)) => format!("{width}x{height}"),
            None if self == Self::Monitor => "monitor".into(),
            None => "window".into(),
        }
    }

    /// Nothing if somebody else wrote it.
    pub fn read(text: &str) -> Option<Self> {
        match text.trim() {
            "window" => Some(Self::Window),
            "monitor" => Some(Self::Monitor),
            size => {
                let (width, height) = size.split_once('x')?;
                let size = (width.parse().ok()?, height.parse().ok()?);
                let known = SIZES.iter().any(|(w, h, _)| (*w, *h) == size);
                known.then_some(Self::Size(size.0, size.1))
            }
        }
    }
}

const FILE: &str = "size";

/// For machines without a choice of their own.
pub fn usual(folder: &Path) -> Choice {
    let text = fs::read_to_string(folder.join(FILE)).unwrap_or_default();
    Choice::read(&text).unwrap_or_default()
}

pub fn keep_usual(folder: &Path, choice: Choice) -> Result<(), Box<dyn Error>> {
    Ok(fs::write(folder.join(FILE), choice.write() + "\n")?)
}

/// Remembers a choice.
pub type Keep = Box<dyn Fn(Choice) -> Result<(), Box<dyn Error>>>;

/// What a line of the menu does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Choose(Choice),
    /// Gives the window this size once, which is that of the host's screen.
    Fit(u32, u32),
}

/// Decides when to ask the host for another size.
pub struct Sizes {
    choice: Choice,
    /// What the host was asked for the last time. `None` if it cannot change its size.
    asked: Option<DisplayMode>,
    /// When something has changed that was not looked at yet.
    changed: Option<Duration>,
    /// The size of the host's screen, once there is a picture.
    shows: Option<(u32, u32)>,
    /// When the user has chosen something, while there is no answer.
    picked: Option<Duration>,
    keep: Keep,
}

impl Sizes {
    pub fn new(choice: Choice, keep: Keep) -> Self {
        Self {
            choice,
            asked: None,
            changed: None,
            shows: None,
            picked: None,
            keep,
        }
    }

    pub fn choice(&self) -> Choice {
        self.choice
    }

    /// The host can change its size, and begins with this one.
    pub fn begin(&mut self, first: DisplayMode, now: Duration) {
        self.asked = Some(first);
        self.changed = Some(now);
    }

    /// The connection has ended.
    pub fn end(&mut self) {
        (self.asked, self.changed) = (None, None);
        (self.shows, self.picked) = (None, None);
    }

    /// The window has another size, or is on another monitor.
    pub fn window_changed(&mut self, now: Duration) {
        if self.asked.is_some() {
            self.changed = Some(now);
        }
    }

    pub fn pick(&mut self, choice: Choice, now: Duration) {
        self.choice = choice;
        self.picked = Some(now);
        // At once.
        self.changed = Some(now.saturating_sub(SETTLED));
        if let Err(e) = (self.keep)(choice) {
            say(&format!("the choice of the size cannot be saved: {e}"));
        }
    }

    /// When to call [`Self::next`].
    pub fn due(&self) -> Option<Duration> {
        self.changed.map(|since| since + SETTLED)
    }

    /// What to ask the host for now, if anything.
    pub fn next(
        &mut self,
        window: (u32, u32),
        monitor: DisplayMode,
        now: Duration,
    ) -> Option<DisplayMode> {
        self.due().filter(|due| now >= *due)?;
        self.changed = None;
        let mode = self.choice.mode(window, monitor);
        // A game may have changed the size since then, and the user wants it back.
        let differs = |mode: DisplayMode| {
            let size = Some((mode.width(), mode.height()));
            self.picked.is_some() && self.shows.is_some() && self.shows != size
        };
        let new = mode.filter(|mode| {
            let asked = self.asked;
            asked.is_some_and(|asked| asked != *mode || differs(*mode))
        });
        if new.is_some() {
            self.asked = new;
        } else {
            self.picked = None;
        }
        new
    }

    /// The host has this size now. Returns whether that is the answer to a choice.
    pub fn shown(&mut self, size: (u32, u32), now: Duration) -> bool {
        self.shows = Some(size);
        let picked = self.picked.take();
        picked.is_some_and(|picked| now.saturating_sub(picked) < ANSWER)
    }

    /// The menu, and what each line stands for. Empty if the host cannot change its size.
    pub fn menu(&self, window: (u32, u32), monitor: DisplayMode) -> Vec<(Line, Item)> {
        if self.asked.is_none() {
            return Vec::new();
        }
        let item = |choice, text: String, aside: &str, on| {
            let line = false;
            let aside = aside.into();
            (
                Line::Choose(choice),
                Item {
                    text,
                    aside,
                    on,
                    line,
                },
            )
        };
        let follow = |choice: Choice, text: &str| {
            let mode = choice.mode(window, monitor);
            let size = mode.map_or_else(String::new, |m| format!("{} x {}", m.width(), m.height()));
            item(choice, text.into(), &size, self.choice == choice)
        };
        let mut menu = vec![
            follow(Choice::Window, "Match window"),
            follow(Choice::Monitor, "Match monitor"),
        ];
        let now = self.choice.size();
        for (width, height, name) in SIZES {
            let on = now == Some((width, height));
            let choice = Choice::Size(width, height);
            menu.push(item(choice, format!("{width} x {height}"), name, on));
        }
        if let Some((width, height)) = now.filter(|_| !menu.iter().any(|(_, item)| item.on)) {
            menu.push(item(
                self.choice,
                format!("{width} x {height}"),
                "Given",
                true,
            ));
        }
        menu[2].1.line = true;
        // Last, so that the others stay where they are when it comes or goes.
        if let Some((width, height)) = self.shows.filter(|shows| !nearly(*shows, window)) {
            let fit = Item {
                text: "Fit window to host".into(),
                aside: format!("{width} x {height}"),
                on: false,
                line: true,
            };
            menu.push((Line::Fit(width, height), fit));
        }
        menu
    }
}

/// Windows can have odd sizes, and pictures cannot.
fn nearly(a: (u32, u32), b: (u32, u32)) -> bool {
    a.0.abs_diff(b.0) <= 1 && a.1.abs_diff(b.1) <= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(text: &str) -> DisplayMode {
        text.parse().unwrap()
    }

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn sizes(choice: Choice) -> Sizes {
        Sizes::new(choice, Box::new(|_| Ok(())))
    }

    #[test]
    fn the_size_is_one_that_hosts_can_make() {
        let monitor = mode("5120x1440@240");
        let window = |size| Choice::Window.mode(size, monitor);
        assert_eq!(window((1911, 1071)), Some(mode("1910x1070@240")));
        assert_eq!(window((300, 2000)), Some(mode("800x2000@240")));
        assert_eq!(window((u32::MAX, 9001)), Some(mode("8192x8192@240")));
        assert_eq!(window((0, 0)), None);
        assert_eq!(Choice::Monitor.mode((0, 0), monitor), Some(monitor));
        let size = Choice::Size(1280, 720).mode((9, 9), monitor);
        assert_eq!(size, Some(mode("1280x720@240")));
    }

    #[test]
    fn the_host_is_asked_once_the_window_keeps_its_size() {
        let monitor = mode("2560x1440@60");
        let mut sizes = sizes(Choice::Window);
        // Before it is known whether the host can do it, nothing is asked.
        sizes.window_changed(ms(0));
        assert_eq!(sizes.due(), None);
        assert!(sizes.menu((1000, 700), monitor).is_empty());

        sizes.begin(mode("1000x700@60"), ms(0));
        assert_eq!(sizes.next((1000, 700), monitor, ms(500)), None);
        assert_eq!(sizes.due(), None);
        for time in (1000..2000).step_by(100) {
            sizes.window_changed(ms(time));
            assert_eq!(sizes.next((time as u32, 700), monitor, ms(time + 90)), None);
        }
        let due = sizes.due().unwrap();
        assert_eq!(due, ms(2400));
        let asked = sizes.next((1900, 700), monitor, due);
        assert_eq!(asked, Some(mode("1900x700@60")));
        assert!(!sizes.shown((1900, 700), ms(2600)));
        // Only once, even if the host has shown another size, and not while minimised.
        sizes.window_changed(ms(3000));
        assert_eq!(sizes.next((1900, 700), monitor, ms(3500)), None);
        sizes.window_changed(ms(4000));
        assert_eq!(sizes.next((0, 0), monitor, ms(4500)), None);

        sizes.end();
        sizes.window_changed(ms(5000));
        assert_eq!(sizes.due(), None);
    }

    #[test]
    fn a_choice_counts_at_once_and_then_the_window_does_not_matter() {
        let monitor = mode("2560x1440@60");
        let mut sizes = sizes(Choice::Window);
        sizes.begin(mode("1000x700@60"), ms(0));
        sizes.pick(Choice::Size(1920, 1080), ms(900));
        let asked = sizes.next((1000, 700), monitor, ms(900));
        assert_eq!(asked, Some(mode("1920x1080@60")));
        assert!(sizes.shown((1920, 1080), ms(1300)));
        assert!(!sizes.shown((1920, 1080), ms(1400)));
        sizes.window_changed(ms(2000));
        assert_eq!(sizes.next((1500, 900), monitor, ms(2500)), None);
        // The same again changes nothing, so there is no answer to wait for.
        sizes.pick(Choice::Size(1920, 1080), ms(3000));
        assert_eq!(sizes.next((1500, 900), monitor, ms(3000)), None);
        // A game changes the size. Only the user brings it back.
        assert!(!sizes.shown((1280, 720), ms(3100)));
        sizes.window_changed(ms(3200));
        assert_eq!(sizes.next((1400, 900), monitor, ms(3700)), None);
        sizes.pick(Choice::Size(1920, 1080), ms(4000));
        let asked = sizes.next((1500, 900), monitor, ms(4000));
        assert_eq!(asked, Some(mode("1920x1080@60")));
        // The host has nothing nearer, so no answer comes, and a later size is not one.
        assert!(!sizes.shown((1366, 768), ms(60000)));
    }

    #[test]
    fn the_window_can_get_the_size_of_the_host() {
        let monitor = mode("2560x1440@60");
        let mut sizes = sizes(Choice::Size(1920, 1080));
        let last = |sizes: &Sizes, window| sizes.menu(window, monitor).pop().unwrap().0;
        sizes.begin(mode("1920x1080@60"), ms(0));
        let usual = sizes.menu((1000, 700), monitor);
        // There is no picture yet.
        assert_eq!(last(&sizes, (1000, 700)), usual[usual.len() - 1].0);
        sizes.shown((1920, 1080), ms(100));
        assert_eq!(last(&sizes, (1000, 700)), Line::Fit(1920, 1080));
        assert_eq!(sizes.menu((1000, 700), monitor)[..usual.len()], usual[..]);
        for fits in [(1920, 1080), (1921, 1081)] {
            assert_eq!(sizes.menu(fits, monitor).len(), usual.len());
        }
        sizes.end();
        assert!(sizes.menu((1000, 700), monitor).is_empty());
    }

    #[test]
    fn the_menu_marks_what_counts_now() {
        let monitor = mode("2560x1440@60");
        for choice in [
            Choice::Window,
            Choice::Monitor,
            Choice::Size(1920, 1080),
            Choice::Given(mode("1920x1080@144")),
            Choice::Given(mode("1000x1000@60")),
        ] {
            let mut sizes = sizes(choice);
            sizes.begin(monitor, ms(0));
            let menu = sizes.menu((1000, 700), monitor);
            assert_eq!(menu.iter().filter(|(_, item)| item.on).count(), 1);
            assert_eq!(menu.iter().filter(|(_, item)| item.line).count(), 1);
        }
    }

    #[test]
    fn the_choice_is_remembered() {
        for choice in [Choice::Window, Choice::Monitor, Choice::Size(3440, 1440)] {
            assert_eq!(Choice::read(&choice.write()), Some(choice));
        }
        for text in ["", "x", "1x1", "-1x5", "99999999999x1", "\0", "1920x1080x1"] {
            assert_eq!(Choice::read(text), None, "{text}");
        }
    }
}
