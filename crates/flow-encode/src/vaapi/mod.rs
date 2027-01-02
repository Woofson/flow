//! VA-API, which encodes on AMD and Intel cards on Linux.
//!
//! We use it directly and not through FFmpeg, because FFmpeg sets the bitrate only once, at
//! the start, and ours has to follow the network all the time. See `docs/adr/0004`.
//!
//! The libraries are loaded when an encoder is created, so programs that use this crate
//! start without them.

mod display;
#[allow(warnings, clippy::all, clippy::undocumented_unsafe_blocks)]
#[rustfmt::skip]
mod ffi;
mod headers;
mod session;

use std::{
    fmt, io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use flow_core::encode::{Encoded, Encoder, EncoderConfig};
use flow_platform_linux::capture::DmaBuf;

use {display::Display, session::Session};

#[derive(Debug)]
pub enum Error {
    /// A library or a function in it is missing.
    Missing(String),
    /// The graphics card cannot be opened.
    Card(PathBuf, io::Error),
    /// The card or its driver cannot do what we need.
    CannotEncode(String),
    Driver(&'static str, String),
    /// The image does not fit the encoder's settings.
    WrongImage(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(what) => write!(f, "VA-API is missing: {what}"),
            Self::Card(path, e) => write!(f, "cannot open {}: {e}", path.display()),
            Self::CannotEncode(why) => write!(f, "this graphics card cannot encode: {why}"),
            Self::Driver(what, why) => write!(f, "VA-API could not {what}: {why}"),
            Self::WrongImage(why) => write!(f, "cannot encode this image: {why}"),
        }
    }
}

impl std::error::Error for Error {}

/// A HEVC encoder for one stream. It belongs to the thread that created it.
pub struct VaapiEncoder {
    session: Session,
    display: Rc<Display>,
}

impl VaapiEncoder {
    /// `card` is the render node of the card that holds the images.
    pub fn new(card: &Path, config: EncoderConfig) -> Result<Self, Error> {
        let display = Rc::new(Display::open(card)?);
        let session = Session::new(Rc::clone(&display), config)?;
        Ok(Self { session, display })
    }

    /// The same for another size. The graphics card stays open. After an error, a new
    /// encoder is needed.
    pub fn resize(self, config: EncoderConfig) -> Result<Self, Error> {
        let Self { session, display } = self;
        drop(session);
        let session = Session::new(Rc::clone(&display), config)?;
        Ok(Self { session, display })
    }

    /// With the name that the driver gives itself and the card, for the log.
    pub fn name(&self) -> String {
        format!("VA-API: {}", self.display.driver())
    }
}

impl Encoder for VaapiEncoder {
    type Image = Arc<DmaBuf>;
    type Error = Error;

    fn encode(&mut self, image: &Arc<DmaBuf>, force_key: bool) -> Result<Encoded<'_>, Error> {
        let start = Instant::now();
        self.session.copy_from(image)?;
        let copied = Instant::now();
        let (data, key) = self.session.encode(force_key)?;
        Ok(Encoded {
            data,
            key,
            import_time: copied - start,
            encode_time: copied.elapsed(),
        })
    }

    fn repeat(&mut self, force_key: bool) -> Result<Encoded<'_>, Error> {
        // The last image is still in the encoder's memory.
        let start = Instant::now();
        let (data, key) = self.session.encode(force_key)?;
        Ok(Encoded {
            data,
            key,
            import_time: Duration::ZERO,
            encode_time: start.elapsed(),
        })
    }

    fn set_bitrate(&mut self, bits_per_second: u32) -> Result<(), Error> {
        self.session.set_bitrate(bits_per_second);
        Ok(())
    }
}
