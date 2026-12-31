//! What the user can choose for each machine.

use std::iter;

use flow_decode::Method;

use crate::{
    machines::Wants,
    size::{self, Choice},
    system,
};

/// What the user can choose for a machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    Size(Choice),
    FullScreen(bool),
    SoundThere(bool),
    Decoder(Option<Method>),
}

impl Want {
    pub fn text(self) -> String {
        match self {
            Self::Size(Choice::Monitor) => "Like the monitor".into(),
            Self::Size(Choice::Size(width, height)) => format!("{width} x {height}"),
            Self::Size(_) => "Like the window".into(),
            Self::FullScreen(false) => "In a window".into(),
            Self::FullScreen(true) => "In full screen".into(),
            Self::SoundThere(false) => "On this computer".into(),
            Self::SoundThere(true) => "On the machine".into(),
            Self::Decoder(None) => "Automatic".into(),
            Self::Decoder(Some(Method::Vulkan)) => "Vulkan".into(),
            Self::Decoder(Some(Method::Vaapi)) => "VAAPI".into(),
            Self::Decoder(Some(Method::Software)) => "Processor".into(),
        }
    }

    /// `usual` is the size without a choice.
    pub fn is_on(self, wants: &Wants, usual: Choice) -> bool {
        match self {
            Self::Size(size) => wants.size.unwrap_or(usual) == size,
            Self::FullScreen(on) => wants.full_screen == on,
            Self::SoundThere(on) => wants.sound_there == on,
            Self::Decoder(method) => wants.decoder == method,
        }
    }

    pub fn choose(self, wants: &mut Wants) {
        match self {
            Self::Size(size) => wants.size = Some(size),
            Self::FullScreen(on) => wants.full_screen = on,
            Self::SoundThere(on) => wants.sound_there = on,
            Self::Decoder(method) => wants.decoder = method,
        }
    }
}

/// The parts of the page: the title, how many buttons are beside each other, and all of them.
pub fn choices() -> [(&'static str, usize, Vec<Want>); 4] {
    let sizes = size::SIZES.iter().map(|(w, h, _)| Choice::Size(*w, *h));
    let sizes = [Choice::Window, Choice::Monitor].into_iter().chain(sizes);
    let methods = system::METHODS.iter().copied().map(Some);
    let methods: Vec<_> = iter::once(None).chain(methods).map(Want::Decoder).collect();
    let full = [false, true].map(Want::FullScreen).into();
    let sound = [false, true].map(Want::SoundThere).into();
    [
        ("Size of its screen", 3, sizes.map(Want::Size).collect()),
        ("The picture begins", 2, full),
        ("The sound plays", 2, sound),
        ("Decoding the video", methods.len(), methods),
    ]
}

#[test]
fn exactly_one_of_each_part_is_on() {
    let mut wants = Wants::default();
    for (_, _, part) in choices() {
        for want in &part {
            want.choose(&mut wants);
            let on = part.iter().filter(|w| w.is_on(&wants, Choice::Monitor));
            assert_eq!(on.collect::<Vec<_>>(), [want]);
        }
    }
    assert!(Want::Size(Choice::Monitor).is_on(&Wants::default(), Choice::Monitor));
}
