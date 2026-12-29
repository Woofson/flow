//! Which size the host's screen should have: it follows the window, unless the user wants
//! something else.

use std::{fs, path::PathBuf, time::Duration};

use flow_core::display::DisplayMode;
use flow_decode::Item;

use crate::say;

/// While somebody drags the edge of the window, its size changes all the time.
const SETTLED: Duration = Duration::from_millis(500);
/// Desktops are no use in smaller sizes.
const LEAST: (u32, u32) = (800, 600);
const MOST: u32 = 8192;

const SIZES: [(u32, u32, &str); 7] = [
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

    fn write(self) -> String {
        match self.size() {
            Some((width, height)) => format!("{width}x{height}\n"),
            None if self == Self::Monitor => "monitor\n".into(),
            None => "window\n".into(),
        }
    }

    /// Nothing if somebody else wrote the file.
    fn read(text: &str) -> Option<Self> {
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

/// Decides when to ask the host for another size.
pub struct Sizes {
    choice: Choice,
    /// What the host was asked for the last time. `None` if it cannot change its size.
    asked: Option<DisplayMode>,
    /// When something has changed that was not looked at yet.
    changed: Option<Duration>,
    /// The user waits for an answer.
    picked: bool,
    /// Remembers the choice.
    file: Option<PathBuf>,
}

impl Sizes {
    /// `only` counts for this time, instead of what the user chose the last time.
    pub fn new(only: Option<Choice>, file: PathBuf) -> Self {
        let saved = || Choice::read(&fs::read_to_string(&file).ok()?);
        Self {
            choice: only.or_else(saved).unwrap_or_default(),
            asked: None,
            changed: None,
            picked: false,
            file: Some(file),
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
        (self.asked, self.changed, self.picked) = (None, None, false);
    }

    /// The window has another size, or is on another monitor.
    pub fn window_changed(&mut self, now: Duration) {
        if self.asked.is_some() {
            self.changed = Some(now);
        }
    }

    pub fn pick(&mut self, choice: Choice, now: Duration) {
        self.choice = choice;
        self.picked = true;
        // At once.
        self.changed = Some(now.saturating_sub(SETTLED));
        if let Some(file) = &self.file
            && let Err(e) = fs::write(file, choice.write())
        {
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
        let new = mode.filter(|mode| self.asked.is_some_and(|asked| asked != *mode));
        if new.is_some() {
            self.asked = new;
        } else {
            self.picked = false;
        }
        new
    }

    /// The host has another size now. Returns whether that is the answer to a choice.
    pub fn shown(&mut self) -> bool {
        std::mem::take(&mut self.picked)
    }

    /// The menu, and what each line stands for. Empty if the host cannot change its size.
    pub fn menu(&self, window: (u32, u32), monitor: DisplayMode) -> Vec<(Choice, Item)> {
        if self.asked.is_none() {
            return Vec::new();
        }
        let item = |choice, text: String, aside: &str, on| {
            let line = false;
            let aside = aside.into();
            (
                choice,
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
        menu
    }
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
        Sizes {
            choice,
            asked: None,
            changed: None,
            picked: false,
            file: None,
        }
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
        assert!(!sizes.shown());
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
        assert!(sizes.shown());
        assert!(!sizes.shown());
        sizes.window_changed(ms(2000));
        assert_eq!(sizes.next((1500, 900), monitor, ms(2500)), None);
        // The same again changes nothing, so there is no answer to wait for.
        sizes.pick(Choice::Size(1920, 1080), ms(3000));
        assert_eq!(sizes.next((1500, 900), monitor, ms(3000)), None);
        assert!(!sizes.shown());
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
