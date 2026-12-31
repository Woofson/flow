//! The icon of the host: what it shows, and what its menu asks for. The icon runs in a
//! program of its own, so that it can never disturb the stream. Both talk in lines of text.

/// The most letters of a client's name.
const LONGEST: usize = 40;

/// What the icon shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nobody is connected.
    Waiting,
    /// This client is connected.
    Connected(String),
}

/// What the user wants from the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Show a code for a new client. The icon does that itself, and the host hears nothing.
    Pair,
    /// Show the clients that may connect. The icon does that itself too.
    Clients,
    /// Say which program this is, and what is inside it. The icon does that itself too.
    About,
    /// End this session, and wait for the next one.
    Disconnect,
    /// End the host.
    Stop,
}

impl Status {
    /// A name that fits into one short line.
    pub fn connected(name: &str) -> Self {
        let plain = name.chars().filter(|c| !c.is_control());
        Self::Connected(plain.take(LONGEST).collect())
    }

    pub fn is_connected(&self) -> bool {
        matches!(self, Self::Connected(_))
    }

    pub fn to_line(&self) -> String {
        match self {
            Self::Waiting => "waiting".into(),
            Self::Connected(name) => format!("connected {name}"),
        }
    }

    pub fn from_line(line: &str) -> Option<Self> {
        match line.split_once(' ') {
            Some(("connected", name)) => Some(Self::connected(name)),
            None if line == "waiting" => Some(Self::Waiting),
            _ => None,
        }
    }

    /// For the user.
    pub fn text(&self) -> String {
        match self {
            Self::Waiting => "Nobody is connected".into(),
            Self::Connected(name) => format!("Connected: {name}"),
        }
    }
}

impl Choice {
    /// In the order of the menu.
    pub const ALL: [Self; 5] = [
        Self::Pair,
        Self::Clients,
        Self::About,
        Self::Disconnect,
        Self::Stop,
    ];

    pub fn to_line(self) -> &'static str {
        match self {
            Self::Pair => "pair",
            Self::Clients => "clients",
            Self::About => "about",
            Self::Disconnect => "disconnect",
            Self::Stop => "stop",
        }
    }

    pub fn from_line(line: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.to_line() == line)
    }

    /// For the user.
    pub fn text(self) -> &'static str {
        match self {
            Self::Pair => "Pair a new machine",
            Self::Clients => "Access list",
            Self::About => "About",
            Self::Disconnect => "Disconnect the client",
            Self::Stop => "Stop the host",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_come_out_as_they_went_in() {
        for status in [Status::Waiting, Status::connected("my old laptop")] {
            assert_eq!(Status::from_line(&status.to_line()), Some(status));
        }
        for choice in Choice::ALL {
            assert_eq!(Choice::from_line(choice.to_line()), Some(choice));
        }
        for line in ["", "waiting for it", "connect", "connected"] {
            assert_eq!(Status::from_line(line), None);
            assert_eq!(Choice::from_line(line), None);
        }
    }

    #[test]
    fn names_stay_on_one_short_line() {
        let line = Status::connected(&format!("a\nstop\r{}", "æ".repeat(500))).to_line();
        assert_eq!(line.lines().count(), 1);
        assert!(line.chars().count() < 60);
    }
}
