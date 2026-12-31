//! The icons of machines. They are common ones, drawn after those of Lucide, because the
//! logos of systems belong to others.

use flow_draw::canvas::Stroke::{self, Line, Ring};
use flow_proto::control::System;

use crate::machines::Machine;

/// What the user can pick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Desktop,
    Laptop,
    Server,
    Tv,
    Gamepad,
    Workshop,
    Home,
}

impl Icon {
    pub const ALL: [Self; 7] = [
        Self::Desktop,
        Self::Laptop,
        Self::Server,
        Self::Tv,
        Self::Gamepad,
        Self::Workshop,
        Self::Home,
    ];

    /// How it is called in the list of machines.
    pub fn name(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Laptop => "laptop",
            Self::Server => "server",
            Self::Tv => "tv",
            Self::Gamepad => "gamepad",
            Self::Workshop => "workshop",
            Self::Home => "home",
        }
    }

    pub fn find(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|icon| icon.name() == name)
    }

    pub fn strokes(self) -> &'static [Stroke] {
        match self {
            Self::Desktop => DESKTOP,
            Self::Laptop => LAPTOP,
            Self::Server => SERVER,
            Self::Tv => TV,
            Self::Gamepad => GAMEPAD,
            Self::Workshop => WORKSHOP,
            Self::Home => HOME,
        }
    }
}

/// What the user has picked, or one for the system of the machine.
pub fn of(machine: &Machine) -> &'static [Stroke] {
    let kind = machine.system.as_ref().map(|system| system.kind);
    match (machine.icon, kind) {
        (Some(icon), _) => icon.strokes(),
        (None, Some(System::WINDOWS)) => WINDOW,
        (None, Some(System::LINUX)) => TERMINAL,
        (None, Some(System::MACOS)) => LAPTOP,
        (None, _) => DESKTOP,
    }
}

/// `info`
pub const INFO: &[Stroke] = &[
    Ring([12.0, 12.0, 10.0]),
    Line([12.0, 16.0, 12.0, 12.0]),
    Line([12.0, 8.0, 12.0, 8.1]),
];
/// `key`
pub const KEY: &[Stroke] = &[
    Stroke::Ring([7.5, 15.5, 5.5]),
    Stroke::Line([21.0, 2.0, 11.4, 11.6]),
    Stroke::Line([15.5, 7.5, 18.5, 10.5]),
    Stroke::Line([18.5, 10.5, 22.0, 7.0]),
    Stroke::Line([22.0, 7.0, 19.0, 4.0]),
];
/// `monitor`
const DESKTOP: &[Stroke] = &[
    Line([2.0, 3.0, 22.0, 3.0]),
    Line([22.0, 3.0, 22.0, 17.0]),
    Line([22.0, 17.0, 2.0, 17.0]),
    Line([2.0, 17.0, 2.0, 3.0]),
    Line([8.0, 21.0, 16.0, 21.0]),
    Line([12.0, 17.0, 12.0, 21.0]),
];
/// `laptop`
const LAPTOP: &[Stroke] = &[
    Line([4.0, 4.0, 20.0, 4.0]),
    Line([20.0, 4.0, 20.0, 16.0]),
    Line([20.0, 16.0, 4.0, 16.0]),
    Line([4.0, 16.0, 4.0, 4.0]),
    Line([2.0, 20.0, 22.0, 20.0]),
];
/// `server`
const SERVER: &[Stroke] = &[
    Line([2.0, 2.0, 22.0, 2.0]),
    Line([22.0, 2.0, 22.0, 10.0]),
    Line([22.0, 10.0, 2.0, 10.0]),
    Line([2.0, 10.0, 2.0, 2.0]),
    Line([2.0, 14.0, 22.0, 14.0]),
    Line([22.0, 14.0, 22.0, 22.0]),
    Line([22.0, 22.0, 2.0, 22.0]),
    Line([2.0, 22.0, 2.0, 14.0]),
    Line([6.0, 6.0, 6.01, 6.0]),
    Line([6.0, 18.0, 6.01, 18.0]),
];
/// `tv`
const TV: &[Stroke] = &[
    Line([2.0, 7.0, 22.0, 7.0]),
    Line([22.0, 7.0, 22.0, 22.0]),
    Line([22.0, 22.0, 2.0, 22.0]),
    Line([2.0, 22.0, 2.0, 7.0]),
    Line([17.0, 2.0, 12.0, 7.0]),
    Line([12.0, 7.0, 7.0, 2.0]),
];
/// `gamepad-2`
const GAMEPAD: &[Stroke] = &[
    Line([6.7, 5.0, 17.3, 5.0]),
    Line([17.3, 5.0, 20.2, 7.2]),
    Line([20.2, 7.2, 21.8, 16.0]),
    Line([21.8, 16.0, 20.6, 18.8]),
    Line([20.6, 18.8, 18.6, 18.8]),
    Line([18.6, 18.8, 15.4, 15.8]),
    Line([15.4, 15.8, 8.6, 15.8]),
    Line([8.6, 15.8, 5.4, 18.8]),
    Line([5.4, 18.8, 3.4, 18.8]),
    Line([3.4, 18.8, 2.2, 16.0]),
    Line([2.2, 16.0, 3.8, 7.2]),
    Line([3.8, 7.2, 6.7, 5.0]),
    Line([6.0, 10.5, 10.0, 10.5]),
    Line([8.0, 8.5, 8.0, 12.5]),
    Line([15.0, 12.0, 15.01, 12.0]),
    Line([17.5, 9.5, 17.51, 9.5]),
];
/// `wrench`
const WORKSHOP: &[Stroke] = &[
    Line([14.7, 6.3, 14.7, 7.7]),
    Line([14.7, 7.7, 16.3, 9.3]),
    Line([16.3, 9.3, 17.7, 9.3]),
    Line([17.7, 9.3, 21.3, 5.7]),
    Line([21.3, 5.7, 21.6, 10.0]),
    Line([21.6, 10.0, 18.5, 13.4]),
    Line([18.5, 13.4, 14.4, 13.8]),
    Line([14.4, 13.8, 7.0, 21.1]),
    Line([7.0, 21.1, 4.6, 21.3]),
    Line([4.6, 21.3, 2.7, 19.4]),
    Line([2.7, 19.4, 2.9, 17.0]),
    Line([2.9, 17.0, 10.2, 9.6]),
    Line([10.2, 9.6, 10.6, 5.5]),
    Line([10.6, 5.5, 14.0, 2.4]),
    Line([14.0, 2.4, 18.3, 2.7]),
    Line([18.3, 2.7, 14.7, 6.3]),
];
/// `house`
const HOME: &[Stroke] = &[
    Line([3.0, 10.0, 12.0, 2.6]),
    Line([12.0, 2.6, 21.0, 10.0]),
    Line([21.0, 10.0, 21.0, 21.0]),
    Line([21.0, 21.0, 3.0, 21.0]),
    Line([3.0, 21.0, 3.0, 10.0]),
    Line([9.0, 21.0, 9.0, 13.0]),
    Line([9.0, 13.0, 15.0, 13.0]),
    Line([15.0, 13.0, 15.0, 21.0]),
];
/// `app-window`
const WINDOW: &[Stroke] = &[
    Line([2.0, 4.0, 22.0, 4.0]),
    Line([22.0, 4.0, 22.0, 20.0]),
    Line([22.0, 20.0, 2.0, 20.0]),
    Line([2.0, 20.0, 2.0, 4.0]),
    Line([2.0, 8.0, 22.0, 8.0]),
    Line([6.0, 4.0, 6.0, 8.0]),
    Line([10.0, 4.0, 10.0, 8.0]),
];
/// `square-terminal`
const TERMINAL: &[Stroke] = &[
    Line([3.0, 3.0, 21.0, 3.0]),
    Line([21.0, 3.0, 21.0, 21.0]),
    Line([21.0, 21.0, 3.0, 21.0]),
    Line([3.0, 21.0, 3.0, 3.0]),
    Line([7.0, 11.0, 9.0, 9.0]),
    Line([9.0, 9.0, 7.0, 7.0]),
    Line([11.0, 13.0, 15.0, 13.0]),
];
/// `sun`
pub const SUN: &[Stroke] = &[
    Ring([12.0, 12.0, 4.0]),
    Line([20.0, 12.0, 22.0, 12.0]),
    Line([17.7, 17.7, 19.1, 19.1]),
    Line([12.0, 20.0, 12.0, 22.0]),
    Line([6.3, 17.7, 4.9, 19.1]),
    Line([4.0, 12.0, 2.0, 12.0]),
    Line([6.3, 6.3, 4.9, 4.9]),
    Line([12.0, 4.0, 12.0, 2.0]),
    Line([17.7, 6.3, 19.1, 4.9]),
];
/// `moon`
pub const MOON: &[Stroke] = &[
    Line([12.0, 3.0, 9.7, 5.8]),
    Line([9.7, 5.8, 9.1, 9.4]),
    Line([9.1, 9.4, 10.6, 12.7]),
    Line([10.6, 12.7, 13.5, 14.7]),
    Line([13.5, 14.7, 17.2, 14.9]),
    Line([17.2, 14.9, 20.9, 12.6]),
    Line([20.9, 12.6, 19.8, 16.6]),
    Line([19.8, 16.6, 16.6, 19.8]),
    Line([16.6, 19.8, 12.3, 21.0]),
    Line([12.3, 21.0, 7.8, 20.0]),
    Line([7.8, 20.0, 4.4, 17.0]),
    Line([4.4, 17.0, 3.0, 12.6]),
    Line([3.0, 12.6, 3.8, 8.2]),
    Line([3.8, 8.2, 7.0, 4.7]),
    Line([7.0, 4.7, 12.0, 3.0]),
];
