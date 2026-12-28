//! The two parts of a host in one test.

use std::io;

use flow_core::{
    link::{NetworkEnd, ScreenEnd},
    live::Now,
};

/// The two parts of a host, with real pipes between them.
pub fn linked(now: Now) -> (NetworkEnd, ScreenEnd) {
    let (from_network, to_screen) = io::pipe().unwrap();
    let (from_screen, to_network) = io::pipe().unwrap();
    (
        NetworkEnd::new(from_screen, to_screen).unwrap(),
        ScreenEnd::new(from_network, to_network, now).unwrap(),
    )
}
