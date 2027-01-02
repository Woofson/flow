//! What a client may do on a host. Everybody who is approved may watch.

use std::{fmt, str::FromStr};

use flow_proto::control::Capability;

use crate::connection::Offer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rights {
    /// Use the mouse and keyboard, and everything that they can do: lock the host, answer
    /// prompts and sign in.
    pub control: bool,
    /// Copy text to the host and from it.
    pub clipboard: bool,
}

impl Rights {
    pub const ALL: Self = Self {
        control: true,
        clipboard: true,
    };
    pub const WATCH: Self = Self {
        control: false,
        clipboard: false,
    };

    /// What a client with these rights is offered, of all that the host can do.
    pub fn limit(self, offer: &Offer) -> Offer {
        let mut offer = offer.clone();
        offer.capabilities.retain(|capability| match *capability {
            Capability::H264
            | Capability::HEVC
            | Capability::HEVC_444
            | Capability::AV1
            | Capability::SOUND
            // Only of its own picture.
            | Capability::RESIZE
            | Capability::LIMIT => true,
            Capability::INPUT | Capability::LOCK | Capability::CTRL_ALT_DEL => self.control,
            Capability::CLIPBOARD => self.clipboard,
            // Whoever adds something new has to say here who may use it.
            _ => false,
        });
        offer
    }
}

/// As in the list of clients.
impl fmt::Display for Rights {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("watch")?;
        for (has, name) in [(self.control, "control"), (self.clipboard, "clipboard")] {
            if has {
                write!(f, ",{name}")?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownRight;

impl fmt::Display for UnknownRight {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a client may watch, control or clipboard, with commas between them")
    }
}

impl std::error::Error for UnknownRight {}

impl FromStr for Rights {
    type Err = UnknownRight;

    fn from_str(text: &str) -> Result<Self, UnknownRight> {
        let mut rights = Self::WATCH;
        for name in text.split(',') {
            match name {
                "watch" => {}
                "control" => rights.control = true,
                "clipboard" => rights.clipboard = true,
                _ => return Err(UnknownRight),
            }
        }
        Ok(rights)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_comes_out_as_it_went_in() {
        for control in [false, true] {
            for clipboard in [false, true] {
                let rights = Rights { control, clipboard };
                assert_eq!(rights.to_string().parse(), Ok(rights));
            }
        }
        assert_eq!(
            "control".parse(),
            Ok(Rights {
                control: true,
                ..Rights::WATCH
            })
        );
        for wrong in [
            "",
            "all",
            "watch,",
            "Control",
            "watch control",
            "control,\u{0}",
        ] {
            assert_eq!(wrong.parse::<Rights>(), Err(UnknownRight), "{wrong:?}");
        }
    }

    #[test]
    fn who_may_only_watch_is_offered_nothing_else() {
        let watch = [
            Capability::HEVC,
            Capability::SOUND,
            Capability::RESIZE,
            Capability::LIMIT,
        ];
        let control = [
            Capability::INPUT,
            Capability::LOCK,
            Capability::CTRL_ALT_DEL,
        ];
        let clipboard = [Capability::CLIPBOARD];
        let all = Offer::new([&watch[..], &control[..], &clipboard[..]].concat());
        assert_eq!(Rights::WATCH.limit(&all).capabilities, watch);
        let only = |control, clipboard| Rights { control, clipboard }.limit(&all).capabilities;
        assert_eq!(only(true, false), [&watch[..], &control[..]].concat());
        assert_eq!(only(false, true), [&watch[..], &clipboard[..]].concat());
        assert_eq!(Rights::ALL.limit(&all).capabilities, all.capabilities);
        let new = Offer::new(vec![Capability(60_000)]);
        assert!(Rights::ALL.limit(&new).capabilities.is_empty());
    }
}
